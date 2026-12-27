//! Captura fixada: uma imagem flutuando por cima das janelas ("fixar print" na busca ou Ctrl+P
//! numa imagem copiada). Arrasta com o mouse, a rodinha muda o tamanho, Ctrl+C copia,
//! clique duplo, botão direito ou Esc fecham. Várias ao mesmo tempo.
//! Ctrl + arrastar leva a imagem (em PNG) para dentro de outro app; E abre o editor de anotações.
//! GDI puro: cada uma segura só o bitmap dela e some por completo ao fechar.

use std::cell::RefCell;
use std::path::Path;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTPin");

struct Pin {
    hwnd: HWND,
    bmp: HBITMAP,
    w: i32,
    h: i32,
    path: std::path::PathBuf,
}

thread_local! {
    static PINS: RefCell<Vec<Pin>> = const { RefCell::new(Vec::new()) };
}

/// Quantas capturas estão fixadas agora.
pub fn count() -> usize {
    PINS.with(|p| p.borrow().len())
}

/// Fixa a imagem (.bmp) na tela, perto do ponteiro. Devolve falso se não deu para abrir.
pub fn show(path: &Path) -> bool {
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let Ok(h) = LoadImageW(None, &HSTRING::from(path.as_os_str()), IMAGE_BITMAP, 0, 0, LR_LOADFROMFILE | LR_CREATEDIBSECTION) else { return false };
        let bmp = HBITMAP(h.0);
        let mut info = BITMAP::default();
        GetObjectW(bmp.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut _));
        let (bw, bh) = (info.bmWidth.max(1), info.bmHeight.abs().max(1));
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let work = crate::sys::monitor_info(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)).rcWork;
        // No máximo 60% da tela, sem aumentar imagem pequena.
        let (mw, mh) = (((work.right - work.left) * 6 / 10).max(80), ((work.bottom - work.top) * 6 / 10).max(80));
        let k = (mw as f32 / bw as f32).min(mh as f32 / bh as f32).min(1.0);
        let (w, h) = (((bw as f32 * k) as i32).max(24), ((bh as f32 * k) as i32).max(24));
        let n = count() as i32;
        let x = (p.x - w / 2 + n * 24).clamp(work.left, (work.right - w).max(work.left));
        let y = (p.y - h / 2 + n * 24).clamp(work.top, (work.bottom - h).max(work.top));
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("Captura fixada — VitralNT"),
            WS_POPUP | WS_BORDER,
            x,
            y,
            w + 2,
            h + 2,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            let _ = DeleteObject(bmp.into());
            return false;
        };
        PINS.with(|v| v.borrow_mut().push(Pin { hwnd, bmp, w: bw, h: bh, path: path.to_path_buf() }));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

fn with_pin<R>(hwnd: HWND, f: impl FnOnce(&Pin) -> R) -> Option<R> {
    PINS.with(|v| v.borrow().iter().find(|p| p.hwnd == hwnd).map(f))
}

fn paint(p: &Pin, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(p.hwnd, &mut rc);
        let mem = CreateCompatibleDC(Some(hdc));
        let old = SelectObject(mem, p.bmp.into());
        SetStretchBltMode(hdc, HALFTONE);
        let _ = StretchBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, p.w, p.h, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }
}

/// Muda o tamanho mantendo a proporção, a partir do centro.
fn zoom(hwnd: HWND, up: bool) {
    let Some((bw, bh)) = with_pin(hwnd, |p| (p.w, p.h)) else { return };
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let cur = (r.right - r.left - 2).max(1);
        let nw = ((cur as f32 * if up { 1.1 } else { 1.0 / 1.1 }) as i32).clamp(48, bw.max(48) * 4);
        let nh = (nw as f32 * bh as f32 / bw as f32) as i32;
        let cx = (r.left + r.right) / 2;
        let cy = (r.top + r.bottom) / 2;
        let _ = SetWindowPos(hwnd, None, cx - nw / 2 - 1, cy - nh / 2 - 1, nw + 2, nh + 2, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn copy_back(hwnd: HWND) {
    if let Some(path) = with_pin(hwnd, |p| p.path.clone()) {
        let img = crate::shelf::ClipImage { path, w: 0, h: 0 };
        crate::shelf::copy_image(hwnd, &img);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                with_pin(hwnd, |p| paint(p, hdc));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            // Arrasta por qualquer ponto da imagem.
            WM_NCHITTEST => {
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                if r.0 == HTCLIENT as isize { LRESULT(HTCAPTION as isize) } else { r }
            }
            WM_MOUSEWHEEL => {
                zoom(hwnd, ((wp.0 >> 16) as u16 as i16) > 0);
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let ctrl = windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0;
                match wp.0 {
                    0x1B => {
                        let _ = DestroyWindow(hwnd);
                    }
                    0x43 if ctrl => copy_back(hwnd),
                    0x45 => {
                        if let Some(path) = with_pin(hwnd, |p| p.path.clone()) {
                            crate::annotate::open(&path);
                        }
                    }
                    0xBB | 0x6B => zoom(hwnd, true),
                    0xBD | 0x6D => zoom(hwnd, false),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_NCLBUTTONDOWN if windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0 => {
                // Ctrl + arrastar: solta a captura num chat, e-mail ou pasta.
                if let Some(path) = with_pin(hwnd, |p| p.path.clone()) {
                    if let Ok(png) = vitral_convert::to_png(&path) {
                        crate::dragout::drag_file(&png);
                    }
                }
                LRESULT(0)
            }
            WM_NCLBUTTONDBLCLK | WM_NCRBUTTONUP | WM_RBUTTONUP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PINS.with(|v| {
                    let mut v = v.borrow_mut();
                    if let Some(i) = v.iter().position(|p| p.hwnd == hwnd) {
                        let p = v.remove(i);
                        let _ = DeleteObject(p.bmp.into());
                    }
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
