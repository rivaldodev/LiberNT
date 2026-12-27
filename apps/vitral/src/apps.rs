//! Apps e janelas para o dock: quais janelas aparecem (as mesmas regras da barra do
//! Windows), a que app cada uma pertence, nomes, ícones, abrir e trazer para a frente.
//!
//! Um app é identificado pelo seu ID de app do Windows (AppUserModelID) quando existe,
//! senão pelo executável. Os apps fixados podem ser atalhos (.lnk), executáveis ou apps
//! da loja (`shell:AppsFolder\<ID>`).

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, ID2D1Bitmap1};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP,
    HGDIOBJ, ReleaseDC,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItemImageFactory, IShellLinkW, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY, ShellExecuteW, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{GUID, HSTRING, Interface, PCWSTR, PWSTR, w};

use vitral_render::Gpu;

/// ID de app do Windows (System.AppUserModel.ID).
const PKEY_APP_ID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };

/// Uma janela que aparece no dock.
#[derive(Clone, Debug)]
pub struct Win {
    pub title: String,
    /// Executável, em minúsculas (caminho completo).
    pub exe: Option<String>,
    pub aumid: Option<String>,
}

/// Um app fixado (ou aberto) no dock.
#[derive(Clone, Debug, Default)]
pub struct AppRef {
    /// O que abrir: atalho, executável ou `shell:AppsFolder\<ID>`.
    pub launch: String,
    pub name: String,
    pub exe: Option<String>,
    pub aumid: Option<String>,
}

impl AppRef {
    /// Esta janela é deste app?
    pub fn owns(&self, w: &Win) -> bool {
        if let (Some(a), Some(b)) = (&self.aumid, &w.aumid) {
            // Os dois dizem quem são: só o ID decide (Brave e um app instalado do Brave são apps diferentes).
            return a.eq_ignore_ascii_case(b);
        }
        match (&self.exe, &w.exe) {
            // Apps da loja moram todos no mesmo executável: só o ID diferencia.
            (Some(a), Some(b)) => !a.ends_with("applicationframehost.exe") && same_program(a, b),
            _ => false,
        }
    }

    /// App a partir de uma janela aberta (não fixado).
    pub fn from_window(w: &Win) -> Self {
        let name = w
            .aumid
            .as_deref()
            .and_then(|a| shell_display_name(&format!("shell:AppsFolder\\{a}")))
            .or_else(|| w.exe.as_deref().and_then(file_description))
            .or_else(|| w.exe.as_deref().map(|e| stem(e).to_string()))
            .unwrap_or_else(|| w.title.clone());
        let launch = match (&w.aumid, &w.exe) {
            (Some(a), _) if shell_item(&format!("shell:AppsFolder\\{a}")).is_some() => format!("shell:AppsFolder\\{a}"),
            (_, Some(e)) => e.clone(),
            (Some(a), None) => format!("shell:AppsFolder\\{a}"),
            _ => String::new(),
        };
        Self { launch, name, exe: w.exe.clone(), aumid: w.aumid.clone() }
    }

    /// App a partir do que foi fixado (atalho, executável ou ID).
    pub fn from_launch(launch: &str) -> Self {
        // Atalho com argumentos (perfil de navegador): `programa?argumentos?nome`.
        // Só abre; as janelas continuam no ícone do próprio navegador.
        if let Some((target, rest)) = launch.split_once('?') {
            let (_, name) = rest.split_once('?').unwrap_or((rest, ""));
            let name = if name.is_empty() { stem(target).to_string() } else { name.to_string() };
            return Self { launch: launch.into(), name, exe: None, aumid: None };
        }
        let lower = launch.to_lowercase();
        if let Some(id) = launch.strip_prefix("shell:AppsFolder\\") {
            let name = shell_display_name(launch).unwrap_or_else(|| id.to_string());
            return Self { launch: launch.into(), name, exe: known_exe(id), aumid: Some(id.to_string()) };
        }
        if lower.ends_with(".lnk") {
            let (target, aumid) = resolve_link(launch);
            let name = stem(launch).to_string();
            let exe = target.map(|t| t.to_lowercase()).or_else(|| aumid.as_deref().and_then(known_exe));
            return Self { launch: launch.into(), name, exe, aumid };
        }
        let name = file_description(&lower).unwrap_or_else(|| stem(launch).to_string());
        Self { launch: launch.into(), name, exe: Some(lower), aumid: None }
    }

    /// Fonte do ícone, na ordem de preferência.
    fn icon_sources(&self) -> Vec<String> {
        let mut v = Vec::new();
        // Apps da loja: o ícone do programa é mais bonito que o bloco colorido da loja.
        let store_tile = self.launch.starts_with("shell:AppsFolder\\");
        if let Some((target, _)) = self.launch.split_once('?') {
            return vec![target.to_string()];
        }
        if let (true, Some(e)) = (store_tile, &self.exe) {
            if !e.ends_with("applicationframehost.exe") && !e.ends_with("explorer.exe") {
                v.push(e.clone());
            }
        }
        if !self.launch.is_empty() {
            v.push(self.launch.clone());
        }
        if let Some(a) = &self.aumid {
            v.push(format!("shell:AppsFolder\\{a}"));
        }
        if let Some(e) = &self.exe {
            v.push(e.clone());
        }
        v
    }
}

/// Mesmo programa? Igual, ou mesmo nome de arquivo com uma pasta dentro da outra
/// (programas que se atualizam sozinhos: `gemini\\gemini.exe` abre `gemini\\app-1.26.0\\gemini.exe`).
fn same_program(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (Some((da, fa)), Some((db, fb))) = (a.rsplit_once('\\'), b.rsplit_once('\\')) else { return false };
    fa == fb && (db.starts_with(&format!("{da}\\")) || da.starts_with(&format!("{db}\\")))
}

fn stem(p: &str) -> &str {
    let file = p.rsplit(['\\', '/']).next().unwrap_or(p);
    file.rsplit_once('.').map(|(a, _)| a).unwrap_or(file)
}

fn wide_to_string(buf: &[u16]) -> String {
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Executável de um processo (minúsculas, caminho completo).
pub fn process_exe(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]).to_lowercase())
    }
}

/// ID de app de uma janela (definido pelo próprio app ou, nos da loja, pelo Windows).
fn window_aumid(hwnd: HWND) -> Option<String> {
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let mut pv = store.GetValue(&PKEY_APP_ID).ok()?;
        let s = PropVariantToStringAlloc(&pv).ok().map(|p| {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        });
        let _ = PropVariantClear(&mut pv);
        s.filter(|s| !s.is_empty())
    }
}

pub fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn window_title(h: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(h);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let n = GetWindowTextW(h, &mut buf);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

/// A janela apareceria na barra de tarefas do Windows?
pub fn is_app_window(h: HWND, own_pid: u32) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return false;
        }
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        let app_window = ex & WS_EX_APPWINDOW.0 != 0;
        if !app_window {
            if ex & WS_EX_TOOLWINDOW.0 != 0 || ex & WS_EX_NOACTIVATE.0 != 0 {
                return false;
            }
            if GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return false;
            }
        }
        // Escondida pelo Windows (outra área de trabalho, app da loja suspenso…).
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4).is_ok() && cloaked != 0 {
            return false;
        }
        if GetWindowTextLengthW(h) == 0 {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        // Das nossas, só o explorador de arquivos é uma janela "de verdade".
        if pid == own_pid {
            return class_name(h) == "VitralNTArquivos";
        }
        !matches!(class_name(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
    }
}

/// Dados de uma janela (sem checar se aparece no dock).
pub fn describe(h: HWND) -> Win {
    let h = hung_window(h).unwrap_or(h);
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    // ID do app: o da janela; senão o do pacote do processo (apps da loja e MSIX).
    let aumid = window_aumid(h).or_else(|| process_aumid(pid));
    Win { title: window_title(h), exe: process_exe(pid), aumid }
}

/// Programa travado: o Windows põe no lugar da janela uma cópia dele ("Nome (Não está
/// respondendo)", classe "Ghost"), que não diz de quem é. Devolve a janela de verdade.
fn hung_window(h: HWND) -> Option<HWND> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    if class_name(h) != "Ghost" {
        return None;
    }
    unsafe {
        let user32 = GetModuleHandleW(windows_core::w!("user32.dll")).ok()?;
        let f = GetProcAddress(user32, windows_core::s!("HungWindowFromGhostWindow"))?;
        let f: unsafe extern "system" fn(HWND) -> HWND = std::mem::transmute(f);
        let real = f(h);
        (!real.is_invalid()).then_some(real)
    }
}

/// Programas do Windows cujo ID não diz o executável.
fn known_exe(id: &str) -> Option<String> {
    id.eq_ignore_ascii_case("Microsoft.Windows.Explorer").then(|| {
        let win = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        format!("{win}\\explorer.exe").to_lowercase()
    })
}

/// ID do app de um processo empacotado (loja/MSIX). None para programas comuns.
fn process_aumid(pid: u32) -> Option<String> {
    use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let r = GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr())));
        let _ = CloseHandle(h);
        (r.0 == 0).then(|| wide_to_string(&buf)).filter(|s| !s.is_empty())
    }
}

fn shell_item(path: &str) -> Option<IShellItem> {
    unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(path), None).ok() }
}

fn shell_display_name(path: &str) -> Option<String> {
    let item = shell_item(path)?;
    unsafe {
        let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty())
    }
}

/// "Descrição do arquivo" do executável (ex.: "Google Chrome").
pub fn file_description(exe: &str) -> Option<String> {
    unsafe {
        let path = HSTRING::from(exe);
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr() as *mut _).ok()?;
        // Idioma/código de página da primeira tradução.
        let mut p: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if !VerQueryValueW(data.as_ptr() as *const _, w!("\\VarFileInfo\\Translation"), &mut p, &mut len).as_bool() || len < 4 {
            return None;
        }
        let lang = *(p as *const u16);
        let cp = *(p as *const u16).add(1);
        let key = HSTRING::from(format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"));
        if !VerQueryValueW(data.as_ptr() as *const _, &key, &mut p, &mut len).as_bool() || len == 0 {
            return None;
        }
        let s = wide_to_string(std::slice::from_raw_parts(p as *const u16, len as usize));
        let s = s.trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Para onde aponta um atalho (.lnk), se for um arquivo ou pasta.
pub fn link_target(lnk: &std::path::Path) -> Option<String> {
    resolve_link(&lnk.to_string_lossy()).0
}

/// Cria um atalho (.lnk) em `dir` apontando para `target`.
pub fn make_shortcut(target: &std::path::Path, dir: &std::path::Path) -> bool {
    let name = target.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Atalho".into());
    shortcut(&target.to_string_lossy(), "", &name, dir)
}

/// Atalho `nome.lnk` em `dir` para um programa, pasta ou app da loja (`shell:AppsFolder\…`).
fn shortcut(target: &str, args: &str, name: &str, dir: &std::path::Path) -> bool {
    let clean: String = name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
    let lnk = dir.join(format!("{clean}.lnk"));
    unsafe {
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return false };
        if target.starts_with("shell:") {
            let mut pidl = std::ptr::null_mut();
            if windows::Win32::UI::Shell::SHParseDisplayName(&HSTRING::from(target), None, &mut pidl, 0, None).is_err() {
                return false;
            }
            let ok = link.SetIDList(pidl).is_ok();
            CoTaskMemFree(Some(pidl as *const _));
            if !ok {
                return false;
            }
        } else {
            if link.SetPath(&HSTRING::from(target)).is_err() {
                return false;
            }
            if let Some(parent) = std::path::Path::new(target).parent() {
                let _ = link.SetWorkingDirectory(&HSTRING::from(parent.as_os_str()));
            }
        }
        if !args.is_empty() {
            let _ = link.SetArguments(&HSTRING::from(args));
        }
        let Ok(file) = link.cast::<IPersistFile>() else { return false };
        file.Save(&HSTRING::from(lnk.as_os_str()), true).is_ok()
    }
}

/// Põe um app do dock num grupo de apps (pasta de atalhos).
pub fn add_to_group(app: &AppRef, dir: &std::path::Path) -> bool {
    let launch = app.launch.as_str();
    let ok = if let Some((program, rest)) = launch.split_once('?') {
        // Perfil de navegador: programa?argumentos?nome
        let args = rest.split_once('?').map_or(rest, |r| r.0);
        shortcut(program, args, &app.name, dir)
    } else if launch.to_lowercase().ends_with(".lnk") {
        let file = std::path::Path::new(launch).file_name().map(|f| dir.join(f));
        file.is_some_and(|f| std::fs::copy(launch, f).is_ok())
    } else {
        shortcut(launch, "", &app.name, dir)
    };
    log::info!("dock: {} {} no grupo", app.name, if ok { "posto" } else { "não pôde ser posto" });
    ok
}

/// Alvo e ID de app de um atalho (.lnk).
fn resolve_link(lnk: &str) -> (Option<String>, Option<String>) {
    unsafe {
        let Ok(link) = CoCreateInstance::<_, IShellLinkW>(&ShellLink, None, CLSCTX_INPROC_SERVER) else { return (None, None) };
        let Ok(file) = link.cast::<IPersistFile>() else { return (None, None) };
        if file.Load(&HSTRING::from(lnk), STGM_READ).is_err() {
            return (None, None);
        }
        let mut buf = [0u16; 1024];
        let target = link
            .GetPath(&mut buf, std::ptr::null_mut(), 0)
            .ok()
            .map(|_| wide_to_string(&buf))
            .filter(|s| !s.is_empty());
        let aumid = link.cast::<IPropertyStore>().ok().and_then(|store| {
            let mut pv = store.GetValue(&PKEY_APP_ID).ok()?;
            let s = PropVariantToStringAlloc(&pv).ok().map(|p| {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            });
            let _ = PropVariantClear(&mut pv);
            s.filter(|s| !s.is_empty())
        });
        (target, aumid)
    }
}

/// Atalhos que você fixou na barra de tarefas do Windows (para começar o dock igual).
pub fn taskbar_pins() -> Vec<String> {
    let Some(base) = std::env::var_os("APPDATA") else { return Vec::new() };
    let dir = Path::new(&base).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(std::time::SystemTime, String)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
        .map(|e| (e.metadata().and_then(|m| m.created()).unwrap_or(std::time::UNIX_EPOCH), e.path().to_string_lossy().into_owned()))
        .collect();
    v.sort();
    v.into_iter().map(|(_, p)| p).collect()
}

/// Ícone do app em `px` × `px`, já na placa de vídeo.
pub fn load_icon(gpu: &Gpu, app: &AppRef, px: u32) -> Option<ID2D1Bitmap1> {
    // App da loja: o logo sem o quadrado colorido que o Windows põe em volta.
    if !app.launch.contains('?') {
        if let Some(logo) = app.aumid.as_deref().and_then(crate::appicon::store_logo) {
            if let Some(b) = load_png(gpu, &logo, px) {
                return Some(b);
            }
        }
    }
    for src in app.icon_sources() {
        if let Some(b) = icon_from(gpu, &src, px) {
            return Some(b);
        }
    }
    None
}

/// Ícone escolhido pela pessoa: imagem (png, jpg…) desenhada como está; .ico/.exe/.lnk
/// pelo ícone do Windows.
pub fn load_custom_icon(gpu: &Gpu, path: &str, px: u32) -> Option<ID2D1Bitmap1> {
    if !std::path::Path::new(path).exists() {
        return None;
    }
    let ext = std::path::Path::new(path).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "tif" | "tiff") {
        load_thumb(gpu, path, px)
    } else {
        icon_from(gpu, path, px)
    }
}

/// PNG do disco em `px` × `px` (mantendo a proporção), pelo WIC.
/// Imagem inteira, reduzida (nunca ampliada) para caber em `max_px` no lado maior.
pub fn load_image_fit(gpu: &Gpu, path: &std::path::Path, max_px: u32) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = wic.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let k = (max_px as f32 / w.max(h) as f32).min(1.0);
        let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeHighQualityCubic).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut buf = vec![0u8; (tw * th * 4) as usize];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut buf).ok()?;
        bitmap_from_bgra_raw(gpu, tw, th, &buf)
    }
}

/// Miniatura grande que o próprio Windows faz (quadro de vídeo, primeira página do PDF).
pub fn load_shell_preview(gpu: &Gpu, path: &str, px: u32) -> Option<ID2D1Bitmap1> {
    let item = shell_item(path)?;
    unsafe {
        let f: IShellItemImageFactory = item.cast().ok()?;
        let hbmp = f.GetImage(SIZE { cx: px as i32, cy: px as i32 }, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let r = bitmap_from_hbitmap(gpu, hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        r
    }
}

fn load_png(gpu: &Gpu, path: &std::path::Path, px: u32) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = wic.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let k = px as f32 / w.max(h) as f32;
        let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeHighQualityCubic).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut buf = vec![0u8; (tw * th * 4) as usize];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut buf).ok()?;
        bitmap_from_bgra(gpu, tw, th, &buf)
    }
}

/// Pasta fixada no dock (vira uma pilha de arquivos ao clicar)?
pub fn is_folder(target: &str) -> bool {
    !target.contains('?') && !target.starts_with("shell:") && std::path::Path::new(target).is_dir()
}

/// Arquivos de uma pasta, os mais recentes primeiro (sem os ocultos).
pub fn folder_items(dir: &str, max: usize) -> Vec<(String, String, bool)> {
    use std::os::windows::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<(std::time::SystemTime, String, String, bool)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            // 0x2 oculto, 0x4 sistema.
            if m.file_attributes() & 0x6 != 0 {
                return None;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.eq_ignore_ascii_case("desktop.ini") {
                return None;
            }
            let shown = if name.to_ascii_lowercase().ends_with(".lnk") { name[..name.len() - 4].to_string() } else { name };
            Some((m.modified().unwrap_or(std::time::UNIX_EPOCH), shown, e.path().to_string_lossy().into_owned(), m.is_dir()))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().take(max).map(|(_, n, p, d)| (n, p, d)).collect()
}

/// Perfil de navegador: (nome mostrado, argumento para abrir).
pub fn browser_profiles(exe: &str) -> Vec<(String, String)> {
    let file = std::path::Path::new(exe).file_name().map(|f| f.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let local = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    let roaming = std::env::var_os("APPDATA").map(std::path::PathBuf::from);
    let chromium = match file.as_str() {
        "chrome.exe" => Some("Google\\Chrome\\User Data"),
        "msedge.exe" => Some("Microsoft\\Edge\\User Data"),
        "brave.exe" => Some("BraveSoftware\\Brave-Browser\\User Data"),
        "vivaldi.exe" => Some("Vivaldi\\User Data"),
        "chromium.exe" => Some("Chromium\\User Data"),
        _ => None,
    };
    let mut out = Vec::new();
    if let (Some(rel), Some(local)) = (chromium, &local) {
        let Ok(text) = std::fs::read_to_string(local.join(rel).join("Local State")) else { return out };
        out = chromium_profiles(&text);
    } else if file == "firefox.exe" {
        if let Some(r) = roaming {
            if let Ok(ini) = std::fs::read_to_string(r.join("Mozilla\\Firefox\\profiles.ini")) {
                for line in ini.lines() {
                    if let Some(name) = line.trim().strip_prefix("Name=") {
                        out.push((name.to_string(), format!("-P \"{name}\"")));
                    }
                }
            }
        }
    }
    out.sort_by_key(|p| p.0.to_lowercase());
    out
}

/// Perfis do arquivo `Local State` dos navegadores Chromium.
fn chromium_profiles(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(v) = vitral_productivity::json::parse(text) else { return out };
    if let Some(vitral_productivity::json::Value::Obj(cache)) = v.get("profile").and_then(|p| p.get("info_cache")) {
        for (dir, info) in cache {
            let name = info.get("name").and_then(|n| n.str()).unwrap_or(dir);
            out.push((name.to_string(), format!("--profile-directory=\"{dir}\"")));
        }
    }
    out
}

/// Pastas de pacotes de ícones: `%APPDATA%\Vitral\pacotes-de-icones\<nome>`.
pub fn icon_packs_dir() -> std::path::PathBuf {
    vitral_core::paths::data_dir().join("pacotes-de-icones")
}

pub fn icon_packs() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(icon_packs_dir())
        .map(|r| r.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    v.sort_by_key(|s| s.to_lowercase());
    v
}

/// Arquivo do pacote para este app: procura pelo nome do programa (chrome.png) e pelo
/// nome mostrado (Google Chrome.png), em png ou ico.
pub fn pack_icon(pack: &str, app: &AppRef) -> Option<String> {
    let dir = icon_packs_dir().join(pack);
    let mut names = Vec::new();
    if let Some(e) = &app.exe {
        if let Some(stem) = std::path::Path::new(e).file_stem() {
            names.push(stem.to_string_lossy().to_lowercase());
        }
    }
    names.push(app.name.to_lowercase());
    if let Some(a) = &app.aumid {
        names.push(a.split('!').next().unwrap_or(a).to_lowercase());
    }
    for n in names {
        for ext in ["png", "ico"] {
            let p = dir.join(format!("{n}.{ext}"));
            if p.exists() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Miniatura de uma imagem (ou o ícone, se não houver miniatura).
pub fn load_thumb(gpu: &Gpu, path: &str, px: u32) -> Option<ID2D1Bitmap1> {
    let item = shell_item(path)?;
    unsafe {
        let f: IShellItemImageFactory = item.cast().ok()?;
        let hbmp = f.GetImage(SIZE { cx: px as i32, cy: px as i32 }, SIIGBF_BIGGERSIZEOK).ok()?;
        let r = bitmap_from_hbitmap(gpu, hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        r
    }
}

fn icon_from(gpu: &Gpu, path: &str, px: u32) -> Option<ID2D1Bitmap1> {
    let item = shell_item(path)?;
    unsafe {
        let f: IShellItemImageFactory = item.cast().ok()?;
        let hbmp = f.GetImage(SIZE { cx: px as i32, cy: px as i32 }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let r = bitmap_from_hbitmap_with(gpu, hbmp, true);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        r
    }
}

/// Ícone (HICON) → imagem para desenhar. Ícones antigos sem transparência usam a máscara.
pub fn bitmap_from_hicon(gpu: &Gpu, icon: HICON) -> Option<ID2D1Bitmap1> {
    if icon.is_invalid() {
        return None;
    }
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(icon, &mut ii).ok()?;
        let color = dib_pixels(ii.hbmColor);
        let mask = dib_pixels(ii.hbmMask);
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
        }
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
        }
        let (w, h, mut px) = color?;
        if !px.chunks_exact(4).any(|p| p[3] != 0) {
            if let Some((mw, _, m)) = mask.filter(|(mw, mh, _)| *mw == w && *mh >= h) {
                let _ = mw;
                for (p, mp) in px.chunks_exact_mut(4).zip(m.chunks_exact(4)) {
                    // Máscara branca = transparente.
                    if mp[0] > 127 {
                        p.copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        p[3] = 255;
                    }
                }
            }
        }
        premultiply_if_needed(&mut px);
        bitmap_from_bgra(gpu, w, h, &px)
    }
}

/// Pixels BGRA (de cima para baixo) de um HBITMAP.
unsafe fn dib_pixels(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    if hbmp.is_invalid() {
        return None;
    }
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbmp.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth.max(1) as u32, bm.bmHeight.unsigned_abs().max(1));
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbmp, 0, h, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (lines != 0).then_some((w, h, px))
    }
}

thread_local! {
    /// Cor dos ícones tingidos (0xRRGGBB) enquanto `tinted` carrega ícones; `None`: cores do app.
    static TINT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Carrega ícones pintados na cor `tint` (ícones tingidos do dock). `None`: como são.
pub fn tinted<T>(tint: Option<u32>, f: impl FnOnce() -> T) -> T {
    let before = TINT.with(|t| t.replace(tint));
    let r = f();
    TINT.with(|t| t.set(before));
    r
}

/// Pinta os pixels (BGRA pré-multiplicado) na cor dada, guardando o claro e o escuro do desenho.
pub fn tint_pixels(px: &mut [u8], rgb: u32) {
    let (tr, tg, tb) = (((rgb >> 16) & 0xFF) as f32 / 255.0, ((rgb >> 8) & 0xFF) as f32 / 255.0, (rgb & 0xFF) as f32 / 255.0);
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as f32 / 255.0;
        if a <= 0.0 {
            continue;
        }
        // Brilho do pixel (sem o alfa), de 0 a 1.
        let l = ((0.0722 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.2126 * p[2] as f32) / 255.0 / a).clamp(0.0, 1.0);
        // Escuro vira a cor funda; claro vira a cor quase branca.
        let k = 0.30 + 0.85 * l;
        let ch = |c: f32| {
            let v = if k <= 1.0 { c * k } else { c + (1.0 - c) * (k - 1.0) * 1.6 };
            (v.clamp(0.0, 1.0) * a * 255.0).round() as u8
        };
        p[0] = ch(tb);
        p[1] = ch(tg);
        p[2] = ch(tr);
    }
}

fn bitmap_from_bgra(gpu: &Gpu, w: u32, h: u32, px: &[u8]) -> Option<ID2D1Bitmap1> {
    if let Some(rgb) = TINT.with(|t| t.get()) {
        let mut own = px.to_vec();
        tint_pixels(&mut own, rgb);
        return bitmap_from_bgra_raw(gpu, w, h, &own);
    }
    bitmap_from_bgra_raw(gpu, w, h, px)
}

pub(crate) fn bitmap_from_bgra_raw(gpu: &Gpu, w: u32, h: u32, px: &[u8]) -> Option<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    unsafe { gpu.d2d.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(px.as_ptr() as *const _), w * 4, &props).ok() }
}

unsafe fn bitmap_from_hbitmap(gpu: &Gpu, hbmp: HBITMAP) -> Option<ID2D1Bitmap1> {
    unsafe { bitmap_from_hbitmap_with(gpu, hbmp, false) }
}

/// Os pontos da imagem do Windows: (largura, altura, BGRA já multiplicado pela transparência).
pub(crate) fn hbitmap_pixels(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbmp.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth.max(1) as u32, bm.bmHeight.unsigned_abs().max(1));
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let lines = GetDIBits(dc, hbmp, 0, h, Some(px.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if lines == 0 {
            return None;
        }
        premultiply_if_needed(&mut px);
        Some((w, h, px))
    }
}

/// `round`: ícone quadrado e opaco ganha cantos arredondados (para combinar no dock).
unsafe fn bitmap_from_hbitmap_with(gpu: &Gpu, hbmp: HBITMAP, round: bool) -> Option<ID2D1Bitmap1> {
    unsafe {
        let (w, h, mut px) = hbitmap_pixels(hbmp)?;
        if round {
            crate::appicon::round_if_square(w, h, &mut px);
        }
        if let Some(rgb) = TINT.with(|t| t.get()) {
            tint_pixels(&mut px, rgb);
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        gpu.d2d.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(px.as_ptr() as *const _), w * 4, &props).ok()
    }
}

/// Os ícones do Windows às vezes vêm com alfa "reto" (cor maior que o alfa); o desenho precisa pré-multiplicado.
/// Sem alfa nenhum (ícones antigos), deixa opaco.
fn premultiply_if_needed(px: &mut [u8]) {
    let any_alpha = px.chunks_exact(4).any(|p| p[3] != 0);
    if !any_alpha {
        for p in px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        return;
    }
    let straight = px.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
}

/// Pede ao Windows para abrir algo, numa thread à parte.
///
/// O ShellExecute pode demorar segundos (apps da loja, atalhos de sites, disco acordando):
/// na thread da interface isso congelava dock, barra e ilha, e o vigia achava que o Vitral
/// tinha travado. Devolve o código do Windows (<= 32 = não abriu) para quem quiser registrar.
pub fn shell_async(verb: &'static str, file: String, params: String, on_done: impl FnOnce(isize) + Send + 'static) {
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let p = HSTRING::from(params.as_str());
        let params = if params.is_empty() { PCWSTR::null() } else { PCWSTR(p.as_ptr()) };
        let r = ShellExecuteW(None, &HSTRING::from(verb), &HSTRING::from(file.as_str()), params, PCWSTR::null(), SW_SHOWNORMAL);
        on_done(r.0 as isize);
        if com {
            CoUninitialize();
        }
    });
}

/// Um app não abriu (`take_failures` diz qual e por quê).
pub const WM_APP_LAUNCH_FAILED: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 70;
static NOTIFY: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static FAILURES: std::sync::Mutex<Vec<(String, String, isize)>> = std::sync::Mutex::new(Vec::new());

/// Janela que recebe `WM_APP_LAUNCH_FAILED`.
pub fn set_notify(h: HWND) {
    NOTIFY.store(h.0 as isize, std::sync::atomic::Ordering::Relaxed);
}

fn report_failure(target: String, code: isize) {
    // O nome sai daqui, fora da thread da interface (pode ler atalho ou perguntar ao Windows).
    let name = AppRef::from_launch(&target).name;
    FAILURES.lock().unwrap().push((target, name, code));
    let h = HWND(NOTIFY.load(std::sync::atomic::Ordering::Relaxed) as *mut _);
    unsafe {
        let _ = PostMessageW(Some(h), WM_APP_LAUNCH_FAILED, WPARAM(0), LPARAM(0));
    }
}

/// (o que foi pedido, nome curto, código do Windows)
pub fn take_failures() -> Vec<(String, String, isize)> {
    std::mem::take(&mut *FAILURES.lock().unwrap())
}

/// Por que não abriu, em palavras (códigos do ShellExecute).
pub fn failure_reason(code: isize) -> &'static str {
    match code {
        2 | 3 | 15..=17 => "O arquivo não existe mais ou mudou de lugar.",
        5 => "O Windows negou o acesso ou o pedido foi cancelado.",
        27 | 31 => "Nenhum programa sabe abrir este arquivo.",
        0 | 8 => "O Windows está sem memória livre.",
        _ => "O Windows não conseguiu abrir.",
    }
}

/// Abre o app (atalho, executável ou app da loja).
pub fn launch(target: &str) {
    if target.is_empty() || open_here(target) {
        return;
    }
    log::info!("dock: abrindo {target}");
    let (file, args) = match target.split_once('?') {
        Some((f, rest)) => (f, rest.split_once('?').map_or(rest, |r| r.0)),
        None => (target, ""),
    };
    // Apps que já rodam no fundo recebem o pedido por outro processo: libera quem abrir para vir à frente.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let t = target.to_string();
    shell_async("open", file.to_string(), args.to_string(), move |r| {
        if r <= 32 {
            log::warn!("dock: o Windows não abriu {t} (código {r})");
            report_failure(t, r);
        }
    });
}

/// Janela que recebe o pedido de abrir pastas no explorador do Vitral (0 = desligado).
static FOLDERS: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

pub fn folders_here(main: HWND) {
    FOLDERS.store(main.0 as isize, std::sync::atomic::Ordering::Relaxed);
}

/// Pasta do disco (ou o próprio Vitral fixado no dock): abre no explorador do Vitral.
fn open_here(target: &str) -> bool {
    let main = FOLDERS.load(std::sync::atomic::Ordering::Relaxed);
    let p = std::path::Path::new(target);
    // Pasta de rede fica com o Windows: conferir se ela existe pode demorar segundos.
    if main == 0 || !p.is_absolute() || target.starts_with(r"\\") {
        return false;
    }
    let me = std::env::current_exe().is_ok_and(|e| e == p);
    if !me && !p.is_dir() {
        return false;
    }
    let ptr = if me { 0 } else { Box::into_raw(Box::new(p.to_path_buf())) as isize };
    use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
    let ok = unsafe { PostMessageW(Some(HWND(main as *mut _)), crate::explorer::WM_APP_OPEN, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(ptr)) }.is_ok();
    if !ok && ptr != 0 {
        drop(unsafe { Box::from_raw(ptr as *mut std::path::PathBuf) });
    }
    ok
}

/// Abre arquivos com um programa (arquivo solto em cima do app no dock).
pub fn open_with(program: &str, files: &[std::path::PathBuf]) {
    let args: Vec<String> = files.iter().map(|f| format!("\"{}\"", f.display())).collect();
    let args = args.join(" ");
    log::info!("dock: abrindo {} arquivo(s) com {program}", files.len());
    let p = program.to_string();
    shell_async("open", program.to_string(), args.to_string(), move |r| {
        if r <= 32 {
            log::warn!("dock: o Windows não abriu os arquivos com {p} (código {r})");
        }
    });
}

/// Dá para abrir como administrador? (Apps da loja não aceitam.)
pub fn can_run_as_admin(target: &str) -> bool {
    let t = target.to_ascii_lowercase();
    !t.is_empty() && !t.starts_with("shell:") && (t.ends_with(".exe") || t.ends_with(".lnk") || t.ends_with(".bat") || t.ends_with(".cmd"))
}

/// Abre como administrador: o próprio Windows pergunta (UAC). O Vitral continua sem admin.
pub fn launch_as_admin(target: &str) {
    if !can_run_as_admin(target) {
        return;
    }
    log::info!("dock: abrindo como administrador {target}");
    shell_async("runas", target.to_string(), String::new(), |r| {
        if r <= 32 {
            log::info!("dock: não abriu como administrador (cancelado ou recusado, código {r})");
        }
    });
}

/// Arquivo de um app do menu Iniciar (`shell:AppsFolder\<ID>`), quando é um programa comum.
/// O ID costuma ser uma pasta conhecida + caminho ("{GUID}\pasta\app.exe") ou o caminho
/// inteiro; apps da Microsoft Store não têm arquivo (devolve None).
pub fn apps_folder_path(id: &str) -> Option<std::path::PathBuf> {
    use windows::Win32::System::Com::CLSIDFromString;
    // App posto pelo Vitral: o ID é o próprio atalho; o arquivo é o programa para onde ele aponta.
    if is_link_id(id) {
        return link_target(Path::new(id)).map(std::path::PathBuf::from).filter(|p| p.is_file());
    }
    use windows::Win32::UI::Shell::{KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let p = if id.starts_with('{') {
        let (guid, rest) = id.split_once('}')?;
        let g = unsafe { CLSIDFromString(&windows_core::HSTRING::from(format!("{guid}}}"))) }.ok()?;
        let folder = unsafe { SHGetKnownFolderPath(&g, KF_FLAG_DEFAULT, None) }.ok()?;
        let s = unsafe { folder.to_string() }.ok();
        unsafe { CoTaskMemFree(Some(folder.0 as *const _)) };
        std::path::PathBuf::from(s?).join(rest.trim_start_matches('\\'))
    } else if id.len() > 3 && id.as_bytes()[1] == b':' {
        std::path::PathBuf::from(id)
    } else {
        return None;
    };
    p.is_file().then_some(p)
}

/// Arquivos abertos por último com este app: a mesma lista que o Windows mostra no menu do app
/// na barra de tarefas. Devolve (nome, caminho). O Windows identifica o app pelo ID dele; para
/// programas sem ID próprio, pelo caminho do .exe escrito a partir da pasta conhecida
/// ("{GUID}\pasta\app.exe").
pub fn recent_docs(app: &AppRef, max: u32) -> Vec<(String, String)> {
    use windows::Win32::System::Com::CLSIDFromString;
    use windows::Win32::UI::Shell::Common::IObjectArray;
    use windows::Win32::UI::Shell::{
        ADLT_RECENT, ApplicationDocumentLists, IApplicationDocumentLists, KF_FLAG_DEFAULT, SHGetKnownFolderPath, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
    };
    let mut ids: Vec<String> = Vec::new();
    if let Some(a) = &app.aumid {
        ids.push(a.clone());
    }
    if let Some(exe) = app.exe.as_deref().filter(|e| !e.is_empty()) {
        let low = exe.to_lowercase();
        // Arquivos de Programas (64 e 32 bits), System32, Windows e AppData\Local.
        for g in ["{6D809377-6AF0-444B-8957-A3773F02200E}", "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}", "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}", "{F38BF404-1D43-42F2-9305-67DE0B28FC23}", "{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}"] {
            let base = unsafe {
                CLSIDFromString(&HSTRING::from(g)).ok().and_then(|guid| SHGetKnownFolderPath(&guid, KF_FLAG_DEFAULT, None).ok()).and_then(|p| {
                    let s = p.to_string().ok();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                })
            };
            if let Some(b) = base.filter(|b| low.starts_with(&format!("{}\\", b.to_lowercase()))) {
                ids.push(format!("{g}{}", &exe[b.len()..]));
                break;
            }
        }
        ids.push(exe.to_string());
    }
    let mut out = Vec::new();
    for id in ids {
        unsafe {
            let Ok(list) = CoCreateInstance::<_, IApplicationDocumentLists>(&ApplicationDocumentLists, None, CLSCTX_INPROC_SERVER) else { break };
            if list.SetAppID(&HSTRING::from(id.as_str())).is_err() {
                continue;
            }
            let Ok(arr) = list.GetList::<IObjectArray>(ADLT_RECENT, max) else { continue };
            for i in 0..arr.GetCount().unwrap_or(0) {
                let Ok(item) = arr.GetAt::<IShellItem>(i) else { continue };
                let get = |k| {
                    item.GetDisplayName(k).ok().and_then(|p| {
                        let s = p.to_string().ok();
                        CoTaskMemFree(Some(p.0 as *const _));
                        s
                    })
                };
                if let (Some(path), Some(name)) = (get(SIGDN_FILESYSPATH), get(SIGDN_NORMALDISPLAY)) {
                    if std::path::Path::new(&path).exists() {
                        out.push((name, path));
                    }
                }
            }
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// Mostra o arquivo do app no Explorador (selecionado).
pub fn show_in_folder(target: &str) {
    if target.is_empty() || target.to_ascii_lowercase().starts_with("shell:") {
        return;
    }
    shell_async("open", "explorer.exe".into(), format!("/select,\"{target}\""), |_| {});
}

/// Muda a cada pedido do usuário: uma conferência antiga não mexe mais em nada.
static ACTIVATION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Traz a janela para a frente (desminimiza se preciso) e confere, fora da thread da
/// interface, se ela apareceu mesmo.
pub fn activate(h: HWND) {
    use std::sync::atomic::Ordering;
    let turn = ACTIVATION.fetch_add(1, Ordering::Relaxed) + 1;
    let before = unsafe { GetForegroundWindow() };
    rescue(h);
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
    }
    if !in_front(h) {
        // O Windows só deixa trazer janelas para a frente quem recebeu a última tecla/clique.
        // Uma tecla vazia (que ninguém usa) nos devolve esse direito; aí tenta de novo.
        crate::keyhook::send_dummy();
        in_front(h);
    }
    // Restaurar e trazer para a frente terminam depois (é o outro programa que responde).
    let (raw, before) = (h.0 as isize, before.0 as isize);
    std::thread::spawn(move || {
        let h = HWND(raw as *mut _);
        for attempt in 0..4 {
            std::thread::sleep(std::time::Duration::from_millis(150 + 150 * attempt));
            unsafe {
                if ACTIVATION.load(Ordering::Relaxed) != turn || !IsWindow(Some(h)).as_bool() {
                    return;
                }
                rescue(h);
                let fg = GetForegroundWindow();
                let iconic = IsIconic(h).as_bool();
                if !iconic && is_front(fg, h) {
                    return;
                }
                // O usuário já foi para outra janela: não rouba a frente dela.
                let mut pid = 0u32;
                GetWindowThreadProcessId(fg, Some(&mut pid));
                if !fg.is_invalid() && fg.0 as isize != before && !is_front(fg, h) && pid != std::process::id() {
                    return;
                }
                if attempt == 3 {
                    log::warn!(
                        "dock: a janela não veio para a frente (programa: {:?}, minimizada: {iconic}, sem responder: {}, na frente: {:?})",
                        exe_of(h),
                        IsHungAppWindow(h).as_bool(),
                        exe_of(fg)
                    );
                    return;
                }
                if iconic {
                    let _ = ShowWindowAsync(h, SW_RESTORE);
                }
                crate::keyhook::send_dummy();
                if !in_front(h) {
                    // O mesmo pedido que o Alt+Tab faz.
                    SwitchToThisWindow(h, true);
                }
            }
        }
    });
}

/// Nome do programa dono da janela (só o arquivo, para o log).
fn exe_of(h: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    process_exe(pid).map(|p| p.rsplit('\\').next().unwrap_or_default().to_string())
}

/// A janela está aberta, mas inteira fora de todos os monitores?
pub fn is_offscreen(h: HWND) -> bool {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromRect};
    let mut r = RECT::default();
    unsafe {
        IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
            && GetWindowRect(h, &mut r).is_ok()
            && MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_invalid()
    }
}

/// Janela aberta fora da tela (monitor desligado, posição guardada errada): traz para o centro
/// do monitor principal. Sem isso ela "abre", mas ninguém vê.
fn rescue(h: HWND) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
    if !is_offscreen(h) {
        return;
    }
    unsafe {
        let mut r = RECT::default();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mon = MonitorFromPoint(Default::default(), MONITOR_DEFAULTTOPRIMARY);
        if GetWindowRect(h, &mut r).is_err() || !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return;
        }
        let t = rescued_rect(r, mi.rcWork);
        log::info!("dock: janela fora da tela ({}, {}): trazendo de volta ({:?})", r.left, r.top, exe_of(h));
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS;
        if let Err(e) = SetWindowPos(h, None, t.left, t.top, t.right - t.left, t.bottom - t.top, flags) {
            log::warn!("dock: não deu para trazer a janela de volta: {e}");
        }
    }
}

/// Onde pôr uma janela que estava fora da tela: centro da área útil. Perto de -32000 (onde o
/// Windows guarda as minimizadas) o tamanho também não vale: usa um tamanho normal.
fn rescued_rect(r: RECT, work: RECT) -> RECT {
    let (ww, wh) = (work.right - work.left, work.bottom - work.top);
    let (w, h) = if r.left <= -30000 || r.top <= -30000 { (ww * 3 / 5, wh * 7 / 10) } else { ((r.right - r.left).min(ww), (r.bottom - r.top).min(wh)) };
    let (x, y) = (work.left + (ww - w) / 2, work.top + (wh - h) / 2);
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// `fg` é a janela `h` ou uma janela dela?
fn is_front(fg: HWND, h: HWND) -> bool {
    unsafe { fg == h || (!fg.is_invalid() && GetAncestor(fg, GA_ROOTOWNER) == GetAncestor(h, GA_ROOTOWNER)) }
}

/// Pede para trazer `h` para a frente e confere se ela (ou uma janela dela) ficou mesmo na frente.
fn in_front(h: HWND) -> bool {
    unsafe {
        let _ = SetForegroundWindow(h);
        is_front(GetForegroundWindow(), h)
    }
}

/// Um "trazer para a frente" que ainda estava insistindo desiste.
pub fn cancel_activation() {
    ACTIVATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub fn minimize(h: HWND) {
    cancel_activation();
    unsafe {
        let _ = ShowWindowAsync(h, SW_MINIMIZE);
    }
}

/// Pede para a janela fechar (o app pode perguntar se quer salvar).
pub fn close(h: HWND) {
    unsafe {
        let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// Número de "não lidas" que muitos apps põem no título da janela: "(3) WhatsApp",
/// "Telegram (5)", "Caixa de entrada (12) - … - Gmail". Só conta formatos que não se
/// confundem com nomes de arquivo ("relatório (2).docx", "Nova pasta (2)").
pub fn badge_count(title: &str, app: &str) -> Option<u32> {
    let t = title.trim();
    let num = |s: &str| s.trim().parse::<u32>().ok().filter(|n| (1..=99_999).contains(n));
    if let Some(rest) = t.strip_prefix('(') {
        if let Some(end) = rest.find(')') {
            if let Some(n) = num(&rest[..end]) {
                return Some(n);
            }
        }
    }
    const WORDS: [&str; 8] = ["inbox", "caixa de entrada", "entrada", "bandeja de entrada", "unread", "não lidas", "mensagens", "bandeja"];
    let app = app.trim().to_lowercase();
    for (i, _) in t.match_indices('(') {
        let rest = &t[i + 1..];
        let Some(end) = rest.find(')') else { continue };
        let Some(n) = num(&rest[..end]) else { continue };
        let before = t[..i].trim_end().to_lowercase();
        let after = rest[end + 1..].trim_start();
        // Logo depois do número vem o fim, um separador ou nada de extensão de arquivo.
        let clean_after = after.is_empty() || after.starts_with(['-', '|', '•', '–', '—', ':']);
        if !clean_after {
            continue;
        }
        if (!app.is_empty() && before == app) || WORDS.iter().any(|w| before.ends_with(w)) {
            return Some(n);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_chromium_profiles() {
        let t = r#"{"profile":{"info_cache":{"Default":{"name":"Pessoal","x":1},"Profile 2":{"name":"Trabalho"}}},"other":[1,2]}"#;
        let p = super::chromium_profiles(t);
        assert_eq!(p.len(), 2);
        assert!(p.iter().any(|(n, a)| n == "Trabalho" && a == "--profile-directory=\"Profile 2\""));
    }

    use super::*;

    #[test]
    fn badge_from_titles() {
        assert_eq!(badge_count("(3) WhatsApp", "WhatsApp"), Some(3));
        assert_eq!(badge_count("(1) Discord | #geral | Servidor", "Discord"), Some(1));
        assert_eq!(badge_count("Telegram (5)", "Telegram"), Some(5));
        assert_eq!(badge_count("Caixa de entrada (12) - fulano@gmail.com - Gmail - Google Chrome", "Google Chrome"), Some(12));
        assert_eq!(badge_count("Inbox (7) - Outlook", "Outlook"), Some(7));
        assert_eq!(badge_count("Nova pasta (2)", "Explorador de Arquivos"), None);
        assert_eq!(badge_count("relatório (2).docx - Word", "Word"), None);
        assert_eq!(badge_count("documento (2).txt - Bloco de Notas", "Bloco de Notas"), None);
        assert_eq!(badge_count("(0) Algo", "Algo"), None);
        assert_eq!(badge_count("Vídeo (2024) - YouTube", "YouTube"), None);
        assert_eq!(badge_count("", ""), None);
    }

    #[test]
    fn premultiply_only_when_straight() {
        let mut a = vec![10, 20, 30, 128, 0, 0, 0, 0];
        premultiply_if_needed(&mut a);
        assert_eq!(a, vec![10, 20, 30, 128, 0, 0, 0, 0], "já pré-multiplicado fica igual");
        let mut b = vec![200, 100, 50, 128];
        premultiply_if_needed(&mut b);
        assert_eq!(b, vec![100, 50, 25, 128]);
        let mut c = vec![1, 2, 3, 0];
        premultiply_if_needed(&mut c);
        assert_eq!(c[3], 255, "sem alfa vira opaco");
    }

    #[test]
    fn same_program_handles_self_updating_apps() {
        assert!(same_program("c:\\x\\gemini\\gemini.exe", "c:\\x\\gemini\\app-1.26.0\\gemini.exe"));
        assert!(!same_program("c:\\x\\gemini\\gemini.exe", "c:\\x\\other\\gemini.exe"));
        assert!(!same_program("c:\\x\\a.exe", "c:\\x\\b.exe"));
    }

    #[test]
    fn owns_by_id_or_exe() {
        let w = Win { title: "x".into(), exe: Some("c:\\a\\chrome.exe".into()), aumid: None };
        let a = AppRef { exe: Some("c:\\a\\chrome.exe".into()), ..Default::default() };
        assert!(a.owns(&w));
        let store = Win { exe: Some("c:\\windows\\system32\\applicationframehost.exe".into()), ..w.clone() };
        let b = AppRef { exe: store.exe.clone(), ..Default::default() };
        assert!(!b.owns(&store), "apps da loja só pelo ID");
        assert_eq!(stem("C:\\x\\Google Chrome.lnk"), "Google Chrome");
        // Apps portáteis: o ID é o atalho e abre direto; os do Windows passam pelo AppsFolder.
        assert!(is_link_id("C:\\Users\\a\\Portable.lnk"));
        assert!(!is_link_id("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(!is_link_id("C:\\Tools\\app.exe"));
        assert_eq!(app_launch("C:\\p\\x.lnk"), "C:\\p\\x.lnk");
        assert_eq!(app_launch("Foo!App"), "shell:AppsFolder\\Foo!App");
        assert!(can_be_app(Path::new("C:\\x\\Tool.EXE")));
        assert!(!can_be_app(Path::new("C:\\x\\foto.png")));
    }
}

/// Todos os apps do menu Iniciar (programas e apps da loja): (nome, ID para `shell:AppsFolder\<ID>`).
/// Chamar num thread com COM iniciado.
pub fn all_apps() -> Vec<(String, String)> {
    use windows::Win32::UI::Shell::{BHID_EnumItems, IEnumShellItems, SIGDN_PARENTRELATIVEPARSING};
    let mut out = Vec::new();
    let Some(folder) = shell_item("shell:AppsFolder") else { return out };
    unsafe {
        let Ok(en) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        loop {
            let mut items = [None];
            let mut got = 0u32;
            if en.Next(&mut items, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(it) = items[0].take() else { break };
            let get = |k| -> Option<String> {
                let p = it.GetDisplayName(k).ok()?;
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const _));
                s.filter(|s| !s.is_empty())
            };
            let (Some(name), Some(id)) = (get(SIGDN_NORMALDISPLAY), get(SIGDN_PARENTRELATIVEPARSING)) else { continue };
            let low = name.to_lowercase();
            // Desinstaladores, leia-me e links da web não são apps.
            if ["uninstall", "desinstal", "readme", "leia-me", "release notes"].iter().any(|w| low.contains(w)) || id.starts_with("http") {
                continue;
            }
            out.push((name, id));
            if out.len() >= 2000 {
                break;
            }
        }
    }
    out
}

/// Pasta do menu Iniciar onde ficam os atalhos dos programas portáteis que você pôs nos apps do
/// Vitral. Estando lá, o programa aparece na grade de apps, na busca e no próprio Iniciar do Windows.
pub fn portable_dir() -> Option<std::path::PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(Path::new(&base).join("Microsoft\\Windows\\Start Menu\\Programs\\VitralNT - apps portáteis"))
}

/// Tipos de arquivo que podem virar um app da grade.
pub fn can_be_app(file: &Path) -> bool {
    let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    ["exe", "lnk", "bat", "cmd", "appref-ms", "url"].contains(&ext.as_str())
}

/// Põe um programa (portátil ou não) nos apps do Vitral: cria o atalho na pasta de [`portable_dir`].
/// Devolve (nome, caminho do programa) ou o motivo de não ter dado. Chamar com COM iniciado.
pub fn add_portable(file: &Path) -> Result<(String, String), &'static str> {
    if !file.exists() {
        return Err("O arquivo não existe mais.");
    }
    if !can_be_app(file) {
        return Err("Só programas (.exe), atalhos e scripts podem virar app.");
    }
    let dir = portable_dir().ok_or("Não achei a pasta do menu Iniciar.")?;
    std::fs::create_dir_all(&dir).map_err(|_| "Não deu para criar a pasta dos apps portáteis.")?;
    let is_lnk = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
    // Atalho para um programa: usa o programa; atalho para outra coisa: copia o atalho como está.
    let target = if is_lnk { link_target(file).filter(|t| t.to_lowercase().ends_with(".exe")) } else { Some(file.to_string_lossy().into_owned()) };
    let name = match &target {
        Some(t) if t.to_lowercase().ends_with(".exe") => file_description(t)
            .filter(|d| d.chars().count() <= 40)
            .unwrap_or_else(|| stem(&file.to_string_lossy()).to_string()),
        _ => stem(&file.to_string_lossy()).to_string(),
    };
    let ok = match &target {
        Some(t) => shortcut(t, "", &name, &dir),
        None => file.file_name().is_some_and(|f| std::fs::copy(file, dir.join(f)).is_ok()),
    };
    if !ok {
        return Err("O Windows não deixou criar o atalho.");
    }
    log::info!("apps: {name} posto nos apps do VitralNT");
    Ok((name, target.unwrap_or_else(|| file.to_string_lossy().into_owned())))
}

/// O atalho (na pasta dos portáteis) que abre este app da grade, se ele foi posto pelo Vitral.
pub fn portable_link_for(id: &str) -> Option<std::path::PathBuf> {
    let dir = portable_dir()?;
    let file = apps_folder_path(id)?;
    let want = file.to_string_lossy().to_lowercase();
    std::fs::read_dir(&dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.to_string_lossy().to_lowercase() == want || link_target(p).is_some_and(|t| t.to_lowercase() == want)
    })
}

/// O ID é o caminho de um atalho da pasta dos portáteis (e não um ID do `shell:AppsFolder`).
pub fn is_link_id(id: &str) -> bool {
    let low = id.to_lowercase();
    id.len() > 3 && id.as_bytes()[1] == b':' && (low.ends_with(".lnk") || low.ends_with(".url"))
}

/// Como abrir um app da grade: pelo `shell:AppsFolder` ou, para os portáteis, pelo atalho.
pub fn app_launch(id: &str) -> String {
    if is_link_id(id) { id.to_string() } else { format!("shell:AppsFolder\\{id}") }
}

/// Os apps da pasta dos portáteis: (nome, caminho do atalho). O Windows demora (ou nem chega) a
/// pôr atalhos novos na lista dele, então o Vitral lê a pasta direto.
pub fn portable_apps() -> Vec<(String, String)> {
    let Some(dir) = portable_dir() else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url")))
        .map(|p| (stem(&p.to_string_lossy()).to_string(), p.to_string_lossy().into_owned()))
        .collect()
}

#[cfg(test)]
mod rescue_tests {
    use super::*;

    const WORK: RECT = RECT { left: 0, top: 30, right: 2560, bottom: 1080 };

    #[test]
    fn janela_presa_nas_minimizadas_ganha_tamanho_normal() {
        let r = rescued_rect(RECT { left: -32000, top: -32000, right: -31839, bottom: -31757 }, WORK);
        assert_eq!((r.left, r.right - r.left), (512, 1536));
        assert!(r.top >= WORK.top && r.bottom <= WORK.bottom);
    }

    #[test]
    fn janela_de_monitor_desligado_mantem_o_tamanho() {
        let r = rescued_rect(RECT { left: 4000, top: 100, right: 4800, bottom: 700 }, WORK);
        assert_eq!((r.right - r.left, r.bottom - r.top), (800, 600));
        let big = rescued_rect(RECT { left: 4000, top: 0, right: 8000, bottom: 3000 }, WORK);
        assert_eq!((big.left, big.top, big.right, big.bottom), (WORK.left, WORK.top, WORK.right, WORK.bottom));
    }

    /// Com uma janela de verdade: `cargo test --release -p vitral resgata -- --ignored`
    #[test]
    #[ignore]
    fn resgata_janela_real_fora_da_tela() {
        unsafe {
            let h = CreateWindowExW(WS_EX_NOACTIVATE, w!("STATIC"), w!("teste"), WS_POPUP, -32000, -32000, 161, 243, None, None, None, None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            assert!(is_offscreen(h));
            rescue(h);
            let ok = !is_offscreen(h);
            let _ = DestroyWindow(h);
            assert!(ok);
        }
    }
}
