//! Gravação de tela em MP4 ou GIF ("gravar tela" / "gravar gif" na busca).
//! 1) Escurece a tela: arraste para escolher a área (um clique = a tela toda; Esc cancela).
//! 2) Uma borda vermelha marca a área e um botão "Parar" fica logo acima. As duas ficam fora da
//!    gravação. 3) O arquivo vai para Vídeos › Vitral e a pasta abre com ele selecionado.
//! A captura roda numa thread própria só enquanto grava; parado, este módulo não gasta nada.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

pub const WM_APP_REC_DONE: u32 = WM_APP + 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Mp4,
    Gif,
    /// Captura de tela (área, janela ou tela inteira) que abre no editor de anotações.
    Shot,
}

const KEY: COLORREF = COLORREF(0x00FF00FF);
const SEL_CLASS: PCWSTR = w!("VitralNTRecSelect");
const FRAME_CLASS: PCWSTR = w!("VitralNTRecFrame");
const CTRL_CLASS: PCWSTR = w!("VitralNTRecCtrl");
const BORDER: i32 = 3;
/// GIF passa de alguns MB rápido: até 60 s. Vídeo: até 30 min.
const GIF_MAX: Duration = Duration::from_secs(60);
const MP4_MAX: Duration = Duration::from_secs(30 * 60);

struct Selecting {
    hwnd: HWND,
    kind: Kind,
    origin: POINT,
    start: Option<POINT>,
    cur: POINT,
}

struct Recording {
    frame: HWND,
    ctrl: HWND,
    stop: Arc<AtomicBool>,
    started: Instant,
    kind: Kind,
}

thread_local! {
    static SEL: RefCell<Option<Selecting>> = const { RefCell::new(None) };
    static REC: RefCell<Option<Recording>> = const { RefCell::new(None) };
    static MAIN: RefCell<HWND> = const { RefCell::new(HWND(std::ptr::null_mut())) };
}

static RESULT: Mutex<Option<Result<PathBuf, String>>> = Mutex::new(None);

pub fn is_busy() -> bool {
    SEL.with(|s| s.borrow().is_some()) || REC.with(|r| r.borrow().is_some())
}

/// Resultado da última gravação (chamar ao receber WM_APP_REC_DONE).
pub fn take_result() -> Option<Result<PathBuf, String>> {
    RESULT.lock().ok()?.take()
}

fn register(class: PCWSTR, cursor: PCWSTR, proc_: WNDPROC) {
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: module.into(),
            hCursor: LoadCursorW(None, cursor).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        });
    }
}

/// Começa: mostra a tela escurecida para escolher a área.
pub fn start(main: HWND, kind: Kind) -> bool {
    if is_busy() {
        return false;
    }
    MAIN.with(|m| *m.borrow_mut() = main);
    register(SEL_CLASS, IDC_CROSS, Some(sel_proc));
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let cw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let ch = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        let module = GetModuleHandleW(None).unwrap_or_default();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            SEL_CLASS,
            w!("Gravar tela — VitralNT"),
            WS_POPUP,
            x,
            y,
            cw,
            ch,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return false;
        };
        let _ = SetLayeredWindowAttributes(hwnd, KEY, 120, LWA_COLORKEY | LWA_ALPHA);
        let _ = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11));
        SEL.with(|s| *s.borrow_mut() = Some(Selecting { hwnd, kind, origin: POINT { x, y }, start: None, cur: POINT::default() }));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(hwnd));
    }
    true
}

/// Para a gravação (botão "Parar" ou "parar gravação" na busca).
pub fn stop() -> bool {
    let Some(r) = REC.with(|r| r.borrow_mut().take()) else { return false };
    r.stop.store(true, Ordering::SeqCst);
    unsafe {
        let _ = DestroyWindow(r.ctrl);
        let _ = DestroyWindow(r.frame);
    }
    true
}

fn norm(a: POINT, b: POINT) -> RECT {
    RECT { left: a.x.min(b.x), top: a.y.min(b.y), right: a.x.max(b.x), bottom: a.y.max(b.y) }
}

fn paint_select(hwnd: HWND) {
    let Some((sel, origin, kind)) = SEL.with(|s| s.borrow().as_ref().map(|s| (s.start.map(|a| norm(a, s.cur)), s.origin, s.kind))) else { return };
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
        let old = SelectObject(mem, bmp.into());
        let black = CreateSolidBrush(COLORREF(0));
        FillRect(mem, &rc, black);
        let _ = DeleteObject(black.into());
        if let Some(r) = sel {
            let hole = CreateSolidBrush(KEY);
            let white = CreateSolidBrush(COLORREF(0x00FFFFFF));
            let frame = RECT { left: r.left - 2, top: r.top - 2, right: r.right + 2, bottom: r.bottom + 2 };
            FillRect(mem, &frame, white);
            FillRect(mem, &r, hole);
            let _ = DeleteObject(hole.into());
            let _ = DeleteObject(white.into());
        }
        // Dica no monitor do ponteiro.
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let m = crate::sys::monitor_info(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)).rcMonitor;
        let hint = match kind {
            Kind::Shot => format!(
                "{}\n{}",
                vitral_core::i18n::tr("Capturar a tela"),
                vitral_core::i18n::tr("Arraste para escolher a área · clique numa janela captura só ela · T = tela inteira · Esc cancela")
            ),
            _ => format!(
                "{}\n{}",
                vitral_core::i18n::tr(if kind == Kind::Gif { "Gravar GIF" } else { "Gravar vídeo" }),
                vitral_core::i18n::tr("Arraste para escolher a área · um clique grava a tela toda · Esc cancela")
            ),
        };
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32;
        let font = CreateFontW(-(20 * dpi / 96), 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        let oldf = SelectObject(mem, font.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(0x00FFFFFF));
        let mut tr = RECT { left: m.left - origin.x, top: m.top - origin.y + 60 * dpi / 96, right: m.right - origin.x, bottom: m.top - origin.y + 160 * dpi / 96 };
        let mut wide: Vec<u16> = hint.encode_utf16().collect();
        DrawTextW(mem, &mut wide, &mut tr, DT_CENTER | DT_NOPREFIX);
        SelectObject(mem, oldf);
        let _ = DeleteObject(font.into());
        let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn client_pt(lp: LPARAM) -> POINT {
    POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 }
}

unsafe extern "system" fn sel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                paint_select(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_LBUTTONDOWN => {
                let p = client_pt(lp);
                SEL.with(|s| {
                    if let Some(s) = s.borrow_mut().as_mut() {
                        s.start = Some(p);
                        s.cur = p;
                    }
                });
                SetCapture(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let p = client_pt(lp);
                let moved = SEL.with(|s| {
                    s.borrow_mut().as_mut().filter(|s| s.start.is_some()).map(|s| s.cur = p).is_some()
                });
                if moved {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                let p = client_pt(lp);
                let Some(s) = SEL.with(|s| s.borrow_mut().take()) else { return LRESULT(0) };
                let _ = DestroyWindow(hwnd);
                let a = s.start.unwrap_or(p);
                let mut r = norm(a, p);
                r.left += s.origin.x;
                r.right += s.origin.x;
                r.top += s.origin.y;
                r.bottom += s.origin.y;
                if r.right - r.left < 16 || r.bottom - r.top < 16 {
                    let at = POINT { x: p.x + s.origin.x, y: p.y + s.origin.y };
                    // Clique sem arrastar: na captura, a janela embaixo; na gravação, a tela toda.
                    r = match (s.kind, window_at(hwnd, at)) {
                        (Kind::Shot, Some(w)) => w,
                        _ => crate::sys::monitor_info(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST)).rcMonitor,
                    };
                }
                if s.kind == Kind::Shot {
                    shot(r);
                } else {
                    begin(r, s.kind);
                }
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 == 0x1B => {
                cancel_select();
                LRESULT(0)
            }
            // T ou Enter: a tela inteira onde está o ponteiro.
            WM_KEYDOWN if wp.0 == 0x54 || wp.0 == 0x0D => {
                let Some(s) = SEL.with(|s| s.borrow_mut().take()) else { return LRESULT(0) };
                let _ = DestroyWindow(hwnd);
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                let r = crate::sys::monitor_info(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)).rcMonitor;
                if s.kind == Kind::Shot {
                    shot(r);
                } else {
                    begin(r, s.kind);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                cancel_select();
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn cancel_select() {
    if let Some(s) = SEL.with(|s| s.borrow_mut().take()) {
        unsafe {
            let _ = ReleaseCapture();
            let _ = DestroyWindow(s.hwnd);
        }
    }
}

pub(crate) fn stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn videos_dir() -> PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let base = unsafe { SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None) }
        .ok()
        .and_then(|p| unsafe {
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            s
        })
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("VitralNT")
}

/// A janela visível logo abaixo da tela escura, no ponto (sem a sombra invisível do Windows).
fn window_at(overlay: HWND, p: POINT) -> Option<RECT> {
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    unsafe {
        let mut h = GetWindow(overlay, GW_HWNDNEXT).ok();
        while let Some(w) = h.filter(|w| !w.is_invalid()) {
            h = GetWindow(w, GW_HWNDNEXT).ok();
            if !IsWindowVisible(w).as_bool() || IsIconic(w).as_bool() {
                continue;
            }
            let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TRANSPARENT.0 != 0 {
                continue;
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            if cloaked != 0 {
                continue;
            }
            let mut r = RECT::default();
            if DwmGetWindowAttribute(w, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
                let _ = GetWindowRect(w, &mut r);
            }
            if p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom && r.right - r.left > 20 && r.bottom - r.top > 20 {
                // Não passa da tela onde está.
                let m = crate::sys::monitor_info(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)).rcMonitor;
                return Some(RECT { left: r.left.max(m.left), top: r.top.max(m.top), right: r.right.min(m.right), bottom: r.bottom.min(m.bottom) });
            }
        }
        None
    }
}

/// Tira a foto da área, guarda em PNG, copia e abre no editor de anotações.
fn shot(r: RECT) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w < 4 || h < 4 {
        return;
    }
    let mut px = vec![0u8; (w * h * 4) as usize];
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(dib) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(mem, dib.into());
            let _ = BitBlt(mem, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY | CAPTUREBLT);
            let _ = GdiFlush();
            let n = px.len();
            px.copy_from_slice(std::slice::from_raw_parts(bits as *const u8, n));
            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
        }
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
    for a in px.chunks_exact_mut(4) {
        a[3] = 255;
    }
    let dir = std::env::temp_dir().join("VitralNT").join("capturas");
    let _ = std::fs::create_dir_all(&dir);
    let out = dir.join(format!("{} {}.png", vitral_core::i18n::tr("Captura"), stamp()));
    if vitral_convert::save_png(&out, w as u32, h as u32, px).is_ok() {
        log::info!("captura {w}×{h}");
        crate::annotate::open_and_copy(&out);
    }
}

/// Liga a borda, o botão e a thread de captura.
fn begin(r: RECT, kind: Kind) {
    let x = r.left;
    let y = r.top;
    // H.264 pede largura e altura pares.
    let w = ((r.right - r.left) & !1).max(16);
    let h = ((r.bottom - r.top) & !1).max(16);
    let dir = videos_dir();
    let _ = std::fs::create_dir_all(&dir);
    let ext = if kind == Kind::Gif { "gif" } else { "mp4" };
    let out = dir.join(format!("{} {}.{ext}", vitral_core::i18n::tr("Gravação"), stamp()));
    register(FRAME_CLASS, IDC_ARROW, Some(frame_proc));
    register(CTRL_CLASS, IDC_HAND, Some(ctrl_proc));
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let Ok(frame) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
            FRAME_CLASS,
            w!(""),
            WS_POPUP,
            x - BORDER,
            y - BORDER,
            w + BORDER * 2,
            h + BORDER * 2,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        let _ = SetLayeredWindowAttributes(frame, KEY, 255, LWA_COLORKEY);
        let _ = SetWindowDisplayAffinity(frame, WINDOW_DISPLAY_AFFINITY(0x11));
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(frame).max(96) as i32;
        let (cw, ch) = (190 * dpi / 96, 34 * dpi / 96);
        // Botão acima da área; se não couber, dentro dela no topo.
        let m = crate::sys::monitor_info(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)).rcMonitor;
        let cy = if y - BORDER - ch - 4 >= m.top { y - BORDER - ch - 4 } else { y + 6 };
        let cx = (x + w - cw).max(m.left);
        let Ok(ctrl) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CTRL_CLASS,
            w!("Parar gravação — VitralNT"),
            WS_POPUP,
            cx,
            cy,
            cw,
            ch,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            let _ = DestroyWindow(frame);
            return;
        };
        let _ = SetWindowDisplayAffinity(ctrl, WINDOW_DISPLAY_AFFINITY(0x11));
        let rgn = CreateRoundRectRgn(0, 0, cw + 1, ch + 1, ch / 2, ch / 2);
        let _ = SetWindowRgn(ctrl, Some(rgn), false);
        let _ = SetTimer(Some(ctrl), 1, 500, None);
        let _ = ShowWindow(frame, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(ctrl, SW_SHOWNOACTIVATE);
        let stop = Arc::new(AtomicBool::new(false));
        let main = MAIN.with(|m| *m.borrow()).0 as isize;
        let flag = stop.clone();
        let spawned = std::thread::Builder::new().name("gravacao".into()).spawn(move || {
            let r = capture_loop(x, y, w, h, kind, &out, &flag);
            if r.is_err() {
                let _ = std::fs::remove_file(&out);
            }
            if let Ok(mut slot) = RESULT.lock() {
                *slot = Some(r);
            }
            let _ = PostMessageW(Some(HWND(main as *mut _)), WM_APP_REC_DONE, WPARAM(0), LPARAM(0));
        });
        if spawned.is_err() {
            let _ = DestroyWindow(ctrl);
            let _ = DestroyWindow(frame);
            return;
        }
        log::info!("gravação começou ({kind:?}, {w}×{h})");
        REC.with(|rc| *rc.borrow_mut() = Some(Recording { frame, ctrl, stop, started: Instant::now(), kind }));
    }
}

/// Captura a área com GDI (inclui o ponteiro) e manda cada quadro ao gravador.
fn capture_loop(x: i32, y: i32, w: i32, h: i32, kind: Kind, out: &std::path::Path, stop: &AtomicBool) -> Result<PathBuf, String> {
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let r = (|| -> Result<PathBuf, String> {
        let (fps, max) = if kind == Kind::Gif { (10u32, GIF_MAX) } else { (20u32, MP4_MAX) };
        let mut mp4 = None;
        let mut gif = None;
        match kind {
            Kind::Mp4 => mp4 = Some(vitral_convert::Mp4Writer::create(out, w as u32, h as u32, fps).map_err(|e| e.message.to_string())?),
            Kind::Gif => gif = Some(vitral_convert::GifWriter::create(out, w as u32, h as u32, 800).map_err(|e| e.message.to_string())?),
            Kind::Shot => return Err("captura não grava".into()),
        }
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                return Err("sem memória para a gravação".into());
            };
            let old = SelectObject(mem, dib.into());
            let len = (w * h * 4) as usize;
            let t0 = Instant::now();
            let step = Duration::from_millis(1000 / fps as u64);
            let mut next = t0;
            // GIF: cada quadro fica na tela até o próximo; guarda um para saber quanto tempo.
            let mut pending: Option<(Vec<u8>, Instant)> = None;
            let mut err = None;
            while !stop.load(Ordering::SeqCst) && t0.elapsed() < max {
                let now = Instant::now();
                if now < next {
                    std::thread::sleep(next - now);
                }
                next += step;
                if Instant::now() > next + step * 4 {
                    // Atrasou muito (PC ocupado): pula quadros em vez de acumular.
                    next = Instant::now() + step;
                }
                let at = Instant::now();
                let _ = BitBlt(mem, 0, 0, w, h, Some(screen), x, y, SRCCOPY | CAPTUREBLT);
                draw_cursor(mem, x, y);
                let _ = GdiFlush();
                let frame = std::slice::from_raw_parts(bits as *const u8, len);
                let r = if let Some(m) = mp4.as_mut() {
                    m.push(frame, (at - t0).as_nanos() as i64 / 100)
                } else if let Some(g) = gif.as_mut() {
                    let r = match pending.take() {
                        Some((px, t)) => g.push(&px, ((at - t).as_millis() / 10).clamp(2, 6000) as u16),
                        None => Ok(()),
                    };
                    pending = Some((frame.to_vec(), at));
                    r
                } else {
                    Ok(())
                };
                if let Err(e) = r {
                    err = Some(e.message.to_string());
                    break;
                }
            }
            if let (Some(g), Some((px, _))) = (gif.as_mut(), pending.take()) {
                let _ = g.push(&px, (100 / fps) as u16);
            }
            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            if let Some(e) = err {
                return Err(e);
            }
        }
        let done = match (mp4, gif) {
            (Some(m), _) => m.finish(),
            (_, Some(g)) => g.finish(),
            _ => return Err("nada gravado".into()),
        };
        done.map_err(|e| e.message.to_string())
    })();
    unsafe {
        CoUninitialize();
    }
    r
}

unsafe fn draw_cursor(dc: HDC, x: i32, y: i32) {
    unsafe {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 {
            return;
        }
        let mut ii = ICONINFO::default();
        if GetIconInfo(HICON(ci.hCursor.0), &mut ii).is_err() {
            return;
        }
        let _ = DrawIconEx(dc, ci.ptScreenPos.x - x - ii.xHotspot as i32, ci.ptScreenPos.y - y - ii.yHotspot as i32, HICON(ci.hCursor.0), 0, 0, 0, None, DI_NORMAL);
        if !ii.hbmMask.is_invalid() {
            let _ = DeleteObject(ii.hbmMask.into());
        }
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
    }
}

unsafe extern "system" fn frame_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let red = CreateSolidBrush(COLORREF(0x003030E8));
                let hole = CreateSolidBrush(KEY);
                FillRect(hdc, &rc, red);
                let inner = RECT { left: BORDER, top: BORDER, right: rc.right - BORDER, bottom: rc.bottom - BORDER };
                FillRect(hdc, &inner, hole);
                let _ = DeleteObject(red.into());
                let _ = DeleteObject(hole.into());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe extern "system" fn ctrl_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let bg = CreateSolidBrush(COLORREF(0x00241E1E));
                FillRect(hdc, &rc, bg);
                let _ = DeleteObject(bg.into());
                let (secs, kind) = REC.with(|r| r.borrow().as_ref().map(|r| (r.started.elapsed().as_secs(), r.kind))).unwrap_or((0, Kind::Mp4));
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32;
                // Bolinha vermelha piscando.
                {
                    let red = CreateSolidBrush(COLORREF(0x003030E8));
                    let oldb = SelectObject(hdc, red.into());
                    let oldp = SelectObject(hdc, GetStockObject(NULL_PEN));
                    let r = 6 * dpi / 96;
                    let cy = rc.bottom / 2;
                    let cx = 16 * dpi / 96;
                    let _ = Ellipse(hdc, cx - r, cy - r, cx + r, cy + r);
                    SelectObject(hdc, oldb);
                    SelectObject(hdc, oldp);
                    let _ = DeleteObject(red.into());
                }
                let font = CreateFontW(-(15 * dpi / 96), 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
                let oldf = SelectObject(hdc, font.into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00FFFFFF));
                let label = if kind == Kind::Gif { "GIF" } else { "" };
                let _ = Kind::Shot;
                let text = format!("{}:{:02} {label}   ■ {}", secs / 60, secs % 60, vitral_core::i18n::tr("Parar"));
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut tr = RECT { left: 30 * dpi / 96, top: 0, right: rc.right - 8, bottom: rc.bottom };
                DrawTextW(hdc, &mut wide, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
                SelectObject(hdc, oldf);
                let _ = DeleteObject(font.into());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_TIMER => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_LBUTTONUP => {
                stop();
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = KillTimer(Some(hwnd), 1);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Ao sair do Vitral: para e espera até 3 s o arquivo ser fechado, para não perder a gravação.
pub fn shutdown() {
    cancel_select();
    if stop() {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(3) && RESULT.lock().map(|r| r.is_none()).unwrap_or(false) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
