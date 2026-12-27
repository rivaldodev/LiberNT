//! Monitores e detecção de tela cheia.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO, MonitorFromPoint, MonitorFromWindow,
};
use windows::Win32::UI::Shell::{QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::*;

pub fn monitors() -> Vec<HMONITOR> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> windows_core::BOOL {
        let v = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        v.push(h);
        TRUE
    }
    let mut v: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn primary_monitor() -> HMONITOR {
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

/// Escala do monitor (1.0 = 100%, 1.5 = 150%).
pub fn monitor_scale(h: HMONITOR) -> f32 {
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x.max(48) as f32 / 96.0
}

pub fn monitor_info(h: HMONITOR) -> MONITORINFO {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(h, &mut mi);
    }
    mi
}

/// Um jogo em tela cheia exclusiva (Direct3D) está rodando?
pub fn is_game_fullscreen() -> bool {
    notification_state() == QUNS_RUNNING_D3D_FULL_SCREEN.0
}

/// Último estado de "não perturbe" do Windows (jogo/apresentação), lido numa thread à parte.
///
/// `SHQueryUserNotificationState` conversa com o Explorer e pode ficar presa por vários
/// segundos (principalmente com a barra do Windows escondida e a nossa bandeja no lugar),
/// então a interface nunca chama ela direto: pede uma leitura nova e usa a última que chegou.
fn notification_state() -> i32 {
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Mutex, OnceLock};
    static STATE: AtomicI32 = AtomicI32::new(0);
    static ASK: OnceLock<Mutex<Sender<()>>> = OnceLock::new();
    let tx = ASK.get_or_init(|| {
        let (tx, rx) = channel::<()>();
        let _ = std::thread::Builder::new().name("estado-tela-cheia".into()).stack_size(64 * 1024).spawn(move || {
            while rx.recv().is_ok() {
                // Junta pedidos acumulados numa leitura só.
                while rx.try_recv().is_ok() {}
                let v = unsafe { SHQueryUserNotificationState() }.map(|s| s.0).unwrap_or(0);
                STATE.store(v, Ordering::Relaxed);
            }
        });
        Mutex::new(tx)
    });
    if let Ok(t) = tx.lock() {
        let _ = t.send(());
    }
    STATE.load(Ordering::Relaxed)
}

/// Há um jogo, vídeo ou apresentação em tela cheia no monitor `hmon`?
/// Janelas apenas maximizadas (com barra de título) não contam.
pub fn is_fullscreen_on(hmon: HMONITOR, ours: HWND) -> bool {
    let state = notification_state();
    state == QUNS_RUNNING_D3D_FULL_SCREEN.0
        || state == QUNS_PRESENTATION_MODE.0
        || foreground_fullscreen_on(hmon, ours).is_some()
}

/// O que fez o Vitral achar que há tela cheia (para o registro; sem o título da janela).
pub fn fullscreen_reason(hmon: HMONITOR, ours: HWND) -> String {
    match foreground_fullscreen_on(hmon, ours) {
        Some(h) => format!("janela {}, estilo {:X}, maximizada {}", crate::apps::class_name(h), unsafe { GetWindowLongW(h, GWL_STYLE) }, unsafe { IsZoomed(h) }.as_bool()),
        None => format!("estado {} do Windows", notification_state()),
    }
}

/// Uma janela que cobre o monitor (inclusive em tela cheia sem bordas).
pub fn foreground_fullscreen_on(hmon: HMONITOR, ours: HWND) -> Option<HWND> {
    unsafe {
        let fg = GetForegroundWindow();
        // A visão das janelas cobre a tela, mas não é um jogo nem um vídeo.
        if fg.is_invalid() || fg == ours || crate::overview::owns(fg) {
            return None;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls) as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        if matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return None;
        }
        if MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) != hmon {
            return None;
        }
        let style = GetWindowLongW(fg, GWL_STYLE) as u32;
        // Maximizada não é tela cheia, mesmo sem barra de título (ChatGPT e outros desenham a deles):
        // quem vai para tela cheia de verdade perde também a borda de redimensionar.
        if IsZoomed(fg).as_bool() && (style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0) {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return None;
        }
        let m = monitor_info(hmon).rcMonitor;
        (r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom).then_some(fg)
    }
}

/// Data e hora locais.
pub fn local_time() -> windows::Win32::Foundation::SYSTEMTIME {
    unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }
}

/// Janela "Abrir" do Windows para escolher um vídeo. `None` se a pessoa cancelar.
/// Escolhe onde salvar (ou qual abrir) a cópia das configurações.
pub fn choose_settings_file(owner: HWND, save: bool) -> Option<String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FOS_OVERWRITEPROMPT, FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog, SIGDN_FILESYSPATH};
    use windows_core::{Interface, w};
    unsafe {
        let d: IFileDialog = if save {
            CoCreateInstance::<_, IFileSaveDialog>(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?.cast().ok()?
        } else {
            CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?.cast().ok()?
        };
        // `.ini`: cópias antigas, só com as configurações.
        let filters = [if save { COMDLG_FILTERSPEC { pszName: w!("VitralNT (*.vitral)"), pszSpec: w!("*.vitral") } } else { COMDLG_FILTERSPEC { pszName: w!("VitralNT (*.vitral, *.ini)"), pszSpec: w!("*.vitral;*.ini") } }];
        d.SetFileTypes(&filters).ok()?;
        let _ = d.SetDefaultExtension(w!("vitral"));
        if save {
            let _ = d.SetFileName(w!("Minha cópia.vitral"));
        }
        let _ = d.SetTitle(&crate::text::tw(if save { "Exportar tudo" } else { "Importar uma cópia" }));
        let options = d.GetOptions().ok()?;
        let _ = d.SetOptions(options | if save { FOS_OVERWRITEPROMPT } else { FOS_FILEMUSTEXIST });
        d.Show(Some(owner)).ok()?;
        let name = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}

/// (identificadores, objetos GDI, objetos USER) deste processo, para achar acúmulo.
pub fn resources() -> (u32, u32, u32) {
    use windows::Win32::System::Threading::{GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources, GetProcessHandleCount};
    unsafe {
        let p = GetCurrentProcess();
        let mut n = 0;
        let _ = GetProcessHandleCount(p, &mut n);
        (n, GetGuiResources(p, GR_GDIOBJECTS), GetGuiResources(p, GR_USEROBJECTS))
    }
}

/// Janela "Abrir" para escolher a imagem do ícone de um app.
pub fn choose_icon(owner: HWND) -> Option<String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows_core::w;
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [COMDLG_FILTERSPEC { pszName: w!("Ícones e imagens"), pszSpec: w!("*.png;*.ico;*.jpg;*.jpeg;*.bmp;*.gif;*.webp;*.exe;*.dll;*.lnk") }];
        d.SetFileTypes(&filters).ok()?;
        let _ = d.SetTitle(&crate::text::tw("Escolha o novo ícone"));
        let options = d.GetOptions().ok()?;
        let _ = d.SetOptions(options | FOS_FILEMUSTEXIST);
        d.Show(Some(owner)).ok()?;
        let name = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}

/// Janela do Windows para escolher uma pasta.
pub fn choose_folder(owner: HWND, title: &str) -> Option<String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::{FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let _ = d.SetTitle(&crate::text::tw(title));
        let options = d.GetOptions().ok()?;
        let _ = d.SetOptions(options | FOS_PICKFOLDERS);
        d.Show(Some(owner)).ok()?;
        let name = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}

pub fn choose_video(owner: HWND) -> Option<String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_FILEMUSTEXIST, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows_core::w;
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [COMDLG_FILTERSPEC { pszName: w!("Vídeos"), pszSpec: w!("*.mp4;*.m4v;*.mov;*.wmv;*.mkv;*.webm;*.avi") }];
        d.SetFileTypes(&filters).ok()?;
        let _ = d.SetTitle(&crate::text::tw("Escolha o vídeo do papel de parede"));
        let options = d.GetOptions().ok()?;
        let _ = d.SetOptions(options | FOS_FILEMUSTEXIST);
        d.Show(Some(owner)).ok()?;
        let name = d.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const _));
        path
    }
}

/// Idioma do teclado da janela em primeiro plano ("ENG", "POR"…) e o próximo layout da lista.
/// Se dois layouts têm o mesmo idioma (ex.: inglês com teclado ABNT2 e com teclado US), junta
/// o país do layout ("ENG BR"). `None` com um layout só (o indicador some, como no Windows).
pub fn keyboard_lang(fg: HWND) -> Option<(String, isize)> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList, HKL};
    unsafe {
        let n = GetKeyboardLayoutList(None);
        if n < 2 {
            return None;
        }
        let mut list = vec![HKL::default(); n as usize];
        let n = GetKeyboardLayoutList(Some(&mut list)) as usize;
        list.truncate(n);
        let tid = if fg.is_invalid() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let cur = GetKeyboardLayout(tid);
        let lang = |h: isize| (h as usize & 0xFFFF) as u32;
        let mut label = locale_info(lang(cur.0 as isize), true);
        if list.iter().filter(|h| lang(h.0 as isize) == lang(cur.0 as isize)).count() > 1 {
            label = format!("{label} {}", locale_info(layout_lang(cur.0 as isize), false));
        }
        let i = list.iter().position(|h| h.0 == cur.0).unwrap_or(0);
        Some((label, list[(i + 1) % list.len()].0 as isize))
    }
}

/// "ENG" (idioma, 3 letras) ou "BR" (país) de um código de idioma do Windows.
fn locale_info(lcid: u32, language: bool) -> String {
    use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SISO639LANGNAME2, LOCALE_SISO3166CTRYNAME};
    let mut buf = [0u16; 9];
    let kind = if language { LOCALE_SISO639LANGNAME2 } else { LOCALE_SISO3166CTRYNAME };
    let len = unsafe { GetLocaleInfoW(lcid, kind, Some(&mut buf)) };
    if len > 1 { String::from_utf16_lossy(&buf[..len as usize - 1]).to_uppercase() } else { "?".into() }
}

/// Idioma do *layout* (as teclas) de um HKL. Layouts variantes (ABNT2, Dvorak…) guardam um
/// "Layout Id" no registro; os outros trazem o idioma direto na parte alta do HKL.
fn layout_lang(hkl: isize) -> u32 {
    let hi = ((hkl as usize >> 16) & 0xFFFF) as u32;
    if hi & 0xF000 != 0xF000 {
        return hi;
    }
    variant_klid(hi & 0x0FFF).map(|k| k & 0xFFFF).unwrap_or(hi)
}

/// KLID (ex.: 0x00010416) do layout com este "Layout Id", lido uma vez do registro.
fn variant_klid(id: u32) -> Option<u32> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW};
    static CACHE: Mutex<Option<HashMap<u32, u32>>> = Mutex::new(None);
    let mut cache = CACHE.lock().ok()?;
    let map = cache.get_or_insert_with(|| {
        let mut map = HashMap::new();
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, windows_core::w!("SYSTEM\\CurrentControlSet\\Control\\Keyboard Layouts"), None, KEY_READ, &mut key).is_err() {
                return map;
            }
            for i in 0.. {
                let mut name = [0u16; 32];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(key, i, Some(windows_core::PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None).is_err() {
                    break;
                }
                let mut val = [0u16; 16];
                let mut size = (val.len() * 2) as u32;
                let ok = RegGetValueW(key, windows_core::PCWSTR(name.as_ptr()), windows_core::w!("Layout Id"), RRF_RT_REG_SZ, None, Some(val.as_mut_ptr().cast()), Some(&mut size));
                if ok.is_ok() {
                    let v = String::from_utf16_lossy(&val[..(size as usize / 2).saturating_sub(1)]);
                    let k = String::from_utf16_lossy(&name[..len as usize]);
                    if let (Ok(v), Ok(k)) = (u32::from_str_radix(v.trim(), 16), u32::from_str_radix(&k, 16)) {
                        map.insert(v, k);
                    }
                }
            }
            let _ = RegCloseKey(key);
        }
        map
    });
    map.get(&id).copied()
}

/// Aviso de volume/brilho do próprio Windows (canto da tela). `false` esconde
/// (a ilha já mostra); `true` devolve. A janela só existe depois da primeira tecla de volume.
pub fn windows_volume_osd(show: bool) {
    unsafe {
        let mut h = None;
        while let Ok(w) = FindWindowExW(None, h, windows_core::w!("NativeHWNDHost"), windows_core::PCWSTR::null()) {
            if FindWindowExW(Some(w), None, windows_core::w!("DirectUIHWND"), windows_core::PCWSTR::null()).is_ok() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(w, Some(&mut pid));
                let explorer = crate::apps::process_exe(pid).is_some_and(|e| e.to_lowercase().ends_with("\\explorer.exe"));
                if explorer && GetWindowTextLengthW(w) == 0 {
                    let _ = ShowWindowAsync(w, if show { SW_RESTORE } else { SW_MINIMIZE });
                }
            }
            h = Some(w);
        }
    }
}

/// Um idioma de teclado instalado.
pub struct KeyboardLayout {
    pub hkl: isize,
    /// "Português (Brasil)".
    pub language: String,
    /// "ABNT2", "Estados Unidos-Internacional"… (vazio se não der para ler).
    pub layout: String,
    pub current: bool,
}

/// Todos os idiomas de teclado instalados, na ordem do Windows.
pub fn keyboard_layouts(fg: HWND) -> Vec<KeyboardLayout> {
    use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SLOCALIZEDDISPLAYNAME};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayout, GetKeyboardLayoutList, HKL};
    unsafe {
        let n = GetKeyboardLayoutList(None);
        let mut list = vec![HKL::default(); n.max(0) as usize];
        let n = GetKeyboardLayoutList(Some(&mut list)) as usize;
        list.truncate(n);
        let tid = if fg.is_invalid() { 0 } else { GetWindowThreadProcessId(fg, None) };
        let cur = GetKeyboardLayout(tid);
        list.iter()
            .map(|h| {
                let lcid = (h.0 as usize & 0xFFFF) as u32;
                let mut buf = [0u16; 128];
                let len = GetLocaleInfoW(lcid, LOCALE_SLOCALIZEDDISPLAYNAME, Some(&mut buf));
                let language = if len > 1 { String::from_utf16_lossy(&buf[..len as usize - 1]) } else { format!("{lcid:04X}") };
                KeyboardLayout { hkl: h.0 as isize, language, layout: layout_name(h.0 as isize).unwrap_or_default(), current: h.0 == cur.0 }
            })
            .collect()
    }
}

/// Nome do layout (as teclas), já no idioma do Windows, lido do registro.
fn layout_name(hkl: isize) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegLoadMUIStringW, RegOpenKeyExW};
    let hi = ((hkl as usize >> 16) & 0xFFFF) as u32;
    let klid = if hi & 0xF000 == 0xF000 { variant_klid(hi & 0x0FFF)? } else { hi };
    let path = format!("SYSTEM\\CurrentControlSet\\Control\\Keyboard Layouts\\{klid:08X}");
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, &windows_core::HSTRING::from(path), None, KEY_READ, &mut key).is_err() {
            return None;
        }
        let mut buf = [0u16; 128];
        let mut size = 0u32;
        let r = RegLoadMUIStringW(key, windows_core::w!("Layout Display Name"), Some(windows_core::PWSTR(buf.as_mut_ptr())), (buf.len() * 2) as u32, Some(&mut size), 0, windows_core::PCWSTR::null());
        let _ = RegCloseKey(key);
        if r.is_err() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..end]);
        (!s.is_empty()).then_some(s)
    }
}

/// Troca o layout do teclado da janela (como Win+Espaço).
pub fn switch_keyboard(fg: HWND, next: isize) {
    unsafe {
        let _ = PostMessageW(Some(fg), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(next));
    }
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;

    #[test]
    fn keyboard_labels() {
        assert_eq!(locale_info(0x0409, true), "ENG");
        assert_eq!(locale_info(0x0416, false), "BR");
        assert_eq!(layout_lang(0x0409_0409), 0x0409);
        assert_eq!(layout_lang(0x0416_0409), 0x0416);
        // ABNT2 (00010416) é uma variante: o Layout Id do registro leva ao idioma 0x0416.
        if let Some(k) = variant_klid(0x0f) {
            assert!(k & 0xFFFF != 0);
        }
    }
}

/// Mostra a área de trabalho só deste monitor (as janelas dos outros ficam como estão);
/// clicar de novo traz de volta as janelas que estavam nele.
pub fn toggle_desktop(hmon: HMONITOR) {
    // Feito pela própria Vitral: o "mostrar a área de trabalho" do Windows passa pela barra de
    // tarefas e não funciona com ela escondida. 1º clique minimiza as janelas; 2º traz de volta.
    use std::sync::Mutex;
    // Janelas minimizadas por monitor: (monitor, janelas).
    static HIDDEN: Mutex<Vec<(isize, Vec<isize>)>> = Mutex::new(Vec::new());
    struct S {
        own: u32,
        out: Vec<HWND>,
    }
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> windows_core::BOOL {
        let s = unsafe { &mut *(lp.0 as *mut S) };
        if crate::apps::is_app_window(h, s.own) {
            s.out.push(h);
        }
        TRUE
    }
    let mut s = S { own: std::process::id(), out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut _ as isize));
    }
    // Da de cima para a de baixo; só as que estão à mostra neste monitor.
    let shown: Vec<HWND> = s.out.into_iter().filter(|h| unsafe { !IsIconic(*h).as_bool() && MonitorFromWindow(*h, MONITOR_DEFAULTTONEAREST) == hmon }).collect();
    let mut all = HIDDEN.lock().unwrap();
    let key = hmon.0 as isize;
    let k = match all.iter().position(|(m, _)| *m == key) {
        Some(k) => k,
        None => {
            all.push((key, Vec::new()));
            all.len() - 1
        }
    };
    let hidden = &mut all[k].1;
    if shown.is_empty() && !hidden.is_empty() {
        // Área de trabalho à mostra: devolve as janelas, a de baixo primeiro (a de cima fica na frente).
        let list = std::mem::take(hidden);
        let mut top = None;
        for h in list.iter().rev().map(|h| HWND(*h as *mut _)) {
            if unsafe { IsWindow(Some(h)).as_bool() && IsIconic(h).as_bool() } {
                unsafe {
                    let _ = ShowWindowAsync(h, SW_RESTORE);
                }
                top = Some(h);
            }
        }
        if let Some(h) = top {
            unsafe {
                let _ = SetForegroundWindow(h);
            }
        }
        log::info!("área de trabalho: {} janela(s) de volta", list.len());
        return;
    }
    *hidden = shown.iter().map(|h| h.0 as isize).collect();
    for h in &shown {
        unsafe {
            let _ = ShowWindowAsync(*h, SW_MINIMIZE);
        }
    }
    log::info!("área de trabalho: {} janela(s) minimizada(s)", shown.len());
}

/// Janela "Abrir" para escolher programas (um ou vários) e pô-los nos apps do Vitral.
pub fn choose_programs(owner: HWND) -> Vec<std::path::PathBuf> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_NODEREFERENCELINKS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH};
    use windows_core::w;
    let mut out = Vec::new();
    unsafe {
        let Ok(d) = CoCreateInstance::<_, IFileOpenDialog>(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return out };
        let filters = [COMDLG_FILTERSPEC { pszName: w!("Programas"), pszSpec: w!("*.exe;*.lnk;*.bat;*.cmd;*.appref-ms;*.url") }];
        let _ = d.SetFileTypes(&filters);
        let _ = d.SetTitle(&crate::text::tw("Escolha os programas para pôr nos apps"));
        if let Ok(o) = d.GetOptions() {
            let _ = d.SetOptions(o | FOS_FILEMUSTEXIST | FOS_ALLOWMULTISELECT | FOS_NODEREFERENCELINKS);
        }
        if d.Show(Some(owner)).is_err() {
            return out;
        }
        let Ok(items) = d.GetResults() else { return out };
        let n = items.GetCount().unwrap_or(0);
        for k in 0..n {
            let Ok(it) = items.GetItemAt(k) else { continue };
            let Ok(name) = it.GetDisplayName(SIGDN_FILESYSPATH) else { continue };
            if let Ok(s) = name.to_string() {
                out.push(s.into());
            }
            CoTaskMemFree(Some(name.0 as *const _));
        }
    }
    out
}
