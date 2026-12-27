//! O que o instalador faz de verdade: tudo só para o usuário atual, sem administrador.
//!
//! - Programas em `%LOCALAPPDATA%\Programs\Vitral`.
//! - Atalho no menu Iniciar (e, se pedido, na área de trabalho).
//! - "Abrir com o Windows" em `HKCU\...\Run` (o mesmo valor que o Vitral usa).
//! - Entrada em "Aplicativos instalados" (`HKCU\...\Uninstall\Vitral`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};
use windows_core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR, w};

pub const VITRAL: &[u8] = include_bytes!(concat!(env!("VITRAL_PAYLOAD_DIR"), "/vitralnt.exe"));
pub const GUARD: &[u8] = include_bytes!(concat!(env!("VITRAL_PAYLOAD_DIR"), "/vitralnt-guard.exe"));
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const UNINSTALL: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\VitralNT");
/// Nome do instalador dentro da pasta do Vitral (serve para desinstalar).
pub const SETUP_NAME: &str = "vitralnt-setup.exe";

/// Pasta padrão: `%LOCALAPPDATA%\Programs\Vitral`.
pub fn default_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("Programs").join("VitralNT")
}

/// Já existe um Vitral nessa pasta?
pub fn installed(dir: &Path) -> bool {
    dir.join("vitralnt.exe").exists()
}

/// Opções escolhidas na tela.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub autostart: bool,
    pub desktop: bool,
    /// Ao desinstalar: apagar também `%APPDATA%\Vitral`.
    pub wipe_settings: bool,
}

/// Etapas, para a tela mostrar o progresso (0..=1) e o texto.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Closing,
    Copying,
    Shortcuts,
    Registering,
    Removing,
    Done,
}

impl Step {
    pub fn label(self) -> &'static str {
        match self {
            Step::Closing => "Fechando o VitralNT aberto…",
            Step::Copying => "Copiando arquivos…",
            Step::Shortcuts => "Criando atalhos…",
            Step::Registering => "Quase lá…",
            Step::Removing => "Removendo…",
            Step::Done => "Tudo pronto!",
        }
    }
    pub fn progress(self) -> f32 {
        match self {
            Step::Closing => 0.12,
            Step::Copying => 0.55,
            Step::Shortcuts => 0.8,
            Step::Registering => 0.93,
            Step::Removing => 0.6,
            Step::Done => 1.0,
        }
    }
}

/// Erros mostrados ao usuário (texto em português; a tela traduz).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    StillRunning,
    Write,
}

impl Failure {
    pub fn label(self) -> &'static str {
        match self {
            Failure::StillRunning => "Não deu para fechar o VitralNT aberto. Feche-o e tente de novo.",
            Failure::Write => "Não deu para gravar os arquivos. Feche o VitralNT e tente de novo.",
        }
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---------- processos ----------

fn process_path(pid: u32) -> Option<PathBuf> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

/// Processos com esse nome de arquivo (ex.: "vitral.exe").
fn pids_named(name: &str) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let end = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..end]).eq_ignore_ascii_case(name) {
                out.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn wait_exit(pid: u32, timeout: Duration) -> bool {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return true };
        let r = WaitForSingleObject(h, timeout.as_millis() as u32);
        let _ = CloseHandle(h);
        r == WAIT_OBJECT_0
    }
}

unsafe extern "system" fn collect_island(hwnd: HWND, lp: LPARAM) -> BOOL {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    if String::from_utf16_lossy(&buf[..n]) == "VitralNTIsland" {
        let list = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        list.push(hwnd);
    }
    true.into()
}

/// Fecha o Vitral que estiver aberto (de qualquer pasta), do jeito normal: a janela principal
/// recebe WM_CLOSE, o Vitral sai e o vigia devolve a barra do Windows.
/// Só força o fechamento de programas dentro de `dir` (os que vamos trocar).
pub fn close_running(dir: &Path) -> bool {
    let mut windows: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(collect_island), LPARAM(&mut windows as *mut _ as isize));
    }
    let mut pids = Vec::new();
    for h in &windows {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(*h, Some(&mut pid));
            let _ = PostMessageW(Some(*h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if pid != 0 {
            pids.push(pid);
        }
    }
    // Copiando arquivos pelo explorador do Vitral: forçar agora deixaria arquivos pela metade.
    let copying = Instant::now();
    while copying_files() && copying.elapsed() < Duration::from_secs(30 * 60) {
        std::thread::sleep(Duration::from_millis(500));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    for pid in pids {
        let left = deadline.saturating_duration_since(Instant::now());
        wait_exit(pid, left);
    }
    // O vigia sai sozinho logo depois do Vitral; espera um pouco e só então força os da nossa pasta.
    let inside = |pid: u32| process_path(pid).is_some_and(|p| p.parent().is_some_and(|d| same_dir(d, dir)));
    for name in ["vitralnt.exe", "vitralnt-guard.exe"] {
        for pid in pids_named(name).into_iter().filter(|p| inside(*p)) {
            if !wait_exit(pid, Duration::from_secs(4)) {
                unsafe {
                    if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                        let _ = TerminateProcess(h, 0);
                        let _ = CloseHandle(h);
                    }
                }
                wait_exit(pid, Duration::from_secs(3));
            }
        }
    }
    !pids_named("vitralnt.exe").into_iter().any(inside)
}

/// O Vitral mantém este nome enquanto copia, move ou apaga arquivos.
fn copying_files() -> bool {
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, windows_core::w!("Local\\VitralNTArquivos")) {
            Ok(h) => {
                let _ = CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

// ---------- arquivos ----------

/// Grava com nome temporário e troca no fim (nunca deixa um exe pela metade).
fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("novo");
    std::fs::write(&tmp, bytes)?;
    let mut tries = 0;
    loop {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) if tries < 20 => {
                tries += 1;
                log::warn!("trocando {}: {e}; tentando de novo", path.display());
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        }
    }
}

fn known_folder(id: &windows_core::GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

fn start_menu_link() -> Option<PathBuf> {
    known_folder(&FOLDERID_Programs).map(|d| d.join("VitralNT.lnk"))
}

fn desktop_link() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop).map(|d| d.join("VitralNT.lnk"))
}

fn make_link(lnk: &Path, target: &Path, workdir: &Path) -> bool {
    unsafe {
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return false };
        if link.SetPath(&HSTRING::from(target.as_os_str())).is_err() {
            return false;
        }
        let _ = link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()));
        let _ = link.SetDescription(&HSTRING::from("VitralNT"));
        let _ = link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0);
        let Ok(file) = link.cast::<IPersistFile>() else { return false };
        file.Save(&HSTRING::from(lnk.as_os_str()), true).is_ok()
    }
}

// ---------- registro ----------

fn set_string(key: HKEY, name: &str, value: &str) {
    let v = wide_z(value);
    let bytes = unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2) };
    unsafe {
        let _ = RegSetValueExW(key, &HSTRING::from(name), None, REG_SZ, Some(bytes));
    }
}

fn set_dword(key: HKEY, name: &str, value: u32) {
    unsafe {
        let _ = RegSetValueExW(key, &HSTRING::from(name), None, REG_DWORD, Some(&value.to_le_bytes()));
    }
}

fn open_key(path: PCWSTR) -> Option<HKEY> {
    let mut key = HKEY::default();
    let r = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, path, None, None, REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None) };
    r.is_ok().then_some(key)
}

fn read_run() -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN, w!("VitralNT"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
    };
    if r.is_err() {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// "Abrir com o Windows" já está ligado (por qualquer cópia do Vitral)?
pub fn autostart_on() -> bool {
    read_run().is_some()
}

fn set_autostart(exe: &Path, on: bool) {
    if on {
        if let Some(k) = open_key(RUN) {
            set_string(k, "VitralNT", &format!("\"{}\" --inicio", exe.display()));
            unsafe {
                let _ = RegCloseKey(k);
            }
        }
    } else {
        unsafe {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("VitralNT"));
        }
    }
}

fn dir_size_kb(dir: &Path) -> u32 {
    std::fs::read_dir(dir)
        .map(|it| it.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum::<u64>())
        .unwrap_or(0)
        .div_ceil(1024) as u32
}

fn register_uninstall(dir: &Path) {
    let Some(k) = open_key(UNINSTALL) else { return };
    let exe = dir.join("vitralnt.exe");
    let setup = dir.join(SETUP_NAME);
    set_string(k, "DisplayName", "VitralNT");
    set_string(k, "DisplayVersion", VERSION);
    set_string(k, "Publisher", "VitralNT (baseado no Vitral, de Thiago Oliveira)");
    set_string(k, "DisplayIcon", &exe.display().to_string());
    set_string(k, "InstallLocation", &dir.display().to_string());
    set_string(k, "UninstallString", &format!("\"{}\" --desinstalar", setup.display()));
    set_string(k, "QuietUninstallString", &format!("\"{}\" --desinstalar --silencioso", setup.display()));
    set_dword(k, "NoModify", 1);
    set_dword(k, "NoRepair", 1);
    set_dword(k, "EstimatedSize", dir_size_kb(dir));
    unsafe {
        let _ = RegCloseKey(k);
    }
}

// ---------- instalar e desinstalar ----------

/// Instala (ou atualiza). `step` é chamado a cada etapa.
pub fn install(dir: &Path, opts: Options, step: &mut dyn FnMut(Step)) -> Result<(), Failure> {
    step(Step::Closing);
    if !close_running(dir) {
        return Err(Failure::StillRunning);
    }
    step(Step::Copying);
    std::fs::create_dir_all(dir).map_err(|e| {
        log::error!("criando {}: {e}", dir.display());
        Failure::Write
    })?;
    let me = std::env::current_exe().ok();
    let setup_target = dir.join(SETUP_NAME);
    let copy_setup = me.as_ref().is_some_and(|m| !same_file(m, &setup_target));
    let setup_bytes = if copy_setup { me.as_ref().and_then(|m| std::fs::read(m).ok()) } else { None };
    for (name, bytes) in [("vitralnt.exe", Some(VITRAL)), ("vitralnt-guard.exe", Some(GUARD)), (SETUP_NAME, setup_bytes.as_deref())] {
        let Some(bytes) = bytes else { continue };
        write_file(&dir.join(name), bytes).map_err(|e| {
            log::error!("gravando {name}: {e}");
            Failure::Write
        })?;
    }
    step(Step::Shortcuts);
    let exe = dir.join("vitralnt.exe");
    if let Some(l) = start_menu_link() {
        make_link(&l, &exe, dir);
    }
    if let Some(l) = desktop_link() {
        if opts.desktop {
            make_link(&l, &exe, dir);
        } else if l.exists() && link_points_into(&l, dir) {
            let _ = std::fs::remove_file(&l);
        }
    }
    step(Step::Registering);
    set_autostart(&exe, opts.autostart);
    register_uninstall(dir);
    log::info!("instalado em {} (versão {VERSION})", dir.display());
    step(Step::Done);
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// O atalho aponta para um programa dentro de `dir`?
fn link_points_into(lnk: &Path, dir: &Path) -> bool {
    unsafe {
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return false };
        let Ok(file) = link.cast::<IPersistFile>() else { return false };
        if file.Load(&HSTRING::from(lnk.as_os_str()), windows::Win32::System::Com::STGM_READ).is_err() {
            return false;
        }
        let mut buf = [0u16; 1024];
        if link.GetPath(&mut buf, std::ptr::null_mut(), 0).is_err() {
            return false;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let target = PathBuf::from(String::from_utf16_lossy(&buf[..end]));
        target.parent().is_some_and(|p| same_dir(p, dir))
    }
}

/// Remove o Vitral da pasta `dir`.
pub fn uninstall(dir: &Path, opts: Options, step: &mut dyn FnMut(Step)) -> Result<(), Failure> {
    step(Step::Closing);
    if !close_running(dir) {
        return Err(Failure::StillRunning);
    }
    step(Step::Removing);
    if read_run().is_some_and(|cmd| cmd.to_lowercase().contains(&dir.display().to_string().to_lowercase())) {
        set_autostart(Path::new(""), false);
    }
    for l in [start_menu_link(), desktop_link()].into_iter().flatten() {
        if l.exists() && link_points_into(&l, dir) {
            let _ = std::fs::remove_file(&l);
        }
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL);
        // Itens do botão direito do Explorer que o Vitral criou (conversor e "Vitral" dos programas).
        for key in [
            w!("Software\\Classes\\*\\shell\\VitralNTConverter"),
            w!("Software\\Classes\\Directory\\shell\\VitralNTConverter"),
            w!("Software\\Classes\\exefile\\shell\\VitralNTApps"),
            w!("Software\\Classes\\lnkfile\\shell\\VitralNTApps"),
        ] {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, key);
        }
    }
    for name in ["vitralnt.exe", "vitralnt-guard.exe", SETUP_NAME] {
        let p = dir.join(name);
        let mut tries = 0;
        while p.exists() && std::fs::remove_file(&p).is_err() && tries < 20 {
            tries += 1;
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    // Só apaga a pasta se ficou vazia (nunca apaga arquivos que não são nossos).
    let _ = std::fs::remove_dir(dir);
    if opts.wipe_settings {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let cfg = PathBuf::from(appdata).join("VitralNT");
            log::info!("apagando as configurações em {}", cfg.display());
            let _ = std::fs::remove_dir_all(cfg);
        }
    }
    log::info!("desinstalado de {}", dir.display());
    step(Step::Done);
    Ok(())
}

/// Abre o Vitral instalado.
pub fn launch(dir: &Path) {
    let exe = dir.join("vitralnt.exe");
    let _ = std::process::Command::new(&exe).current_dir(dir).spawn();
}

/// O desinstalador não consegue apagar a si mesmo enquanto roda: se este exe estiver dentro da
/// pasta do Vitral, ele se copia para a pasta temporária e continua de lá.
pub fn relaunch_from_temp(dir: &Path, args: &[String]) -> bool {
    let Ok(me) = std::env::current_exe() else { return false };
    if !me.parent().is_some_and(|p| same_dir(p, dir)) {
        return false;
    }
    let tmp = std::env::temp_dir().join("vitralnt-desinstalar.exe");
    if std::fs::copy(&me, &tmp).is_err() {
        return false;
    }
    let mut cmd = std::process::Command::new(&tmp);
    cmd.args(args.iter().skip(1)).arg("--destino").arg(dir).arg("--apagar-se");
    cmd.spawn().is_ok()
}

/// A cópia temporária do desinstalador se apaga logo depois de fechar.
pub fn delete_self_later() {
    use std::os::windows::process::CommandExt;
    let Ok(me) = std::env::current_exe() else { return };
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("cmd.exe")
        .raw_arg(format!("/c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"", me.display()))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}
