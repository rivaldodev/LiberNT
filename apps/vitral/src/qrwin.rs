//! Janela simples com um QR Code ("qr texto" na busca). Esc ou clique fecham.
//! GDI puro: não segura memória de vídeo, e some por completo ao fechar.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use crate::phone::qr::Qr;

const CLASS: PCWSTR = w!("VitralNTQr");

struct State {
    hwnd: HWND,
    qr: Qr,
    text: String,
    font: HFONT,
}

thread_local! {
    static OPEN: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn close() {
    if let Some(h) = OPEN.with(|o| o.borrow().as_ref().map(|s| s.hwnd)) {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

/// Mostra o QR Code do texto. Devolve falso se o texto não cabe num QR Code.
pub fn show(owner: HWND, text: &str) -> bool {
    let Some(qr) = Qr::encode(text.as_bytes()) else { return false };
    close();
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let mut p = windows::Win32::Foundation::POINT::default();
        let _ = GetCursorPos(&mut p);
        let mon = MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST);
        let work = crate::sys::monitor_info(mon).rcWork;
        let scale = crate::sys::monitor_scale(mon);
        let px = |v: f32| (v * scale).round() as i32;
        let (w, h) = (px(380.0), px(440.0));
        let title: Vec<u16> = format!("QR Code — VitralNT\0").encode_utf16().collect();
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            PCWSTR(title.as_ptr()),
            WS_CAPTION | WS_SYSMENU | WS_POPUP,
            work.left + (work.right - work.left - w) / 2,
            work.top + (work.bottom - work.top - h) / 2,
            w,
            h,
            Some(owner),
            None,
            Some(module.into()),
            None,
        ) else {
            return false;
        };
        let font = CreateFontW(-px(14.0), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        OPEN.with(|o| *o.borrow_mut() = Some(State { hwnd, qr, text: text.chars().take(300).collect(), font }));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

fn paint(s: &State, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(s.hwnd, &mut rc);
        let white = CreateSolidBrush(COLORREF(0x00ff_ffff));
        let black = CreateSolidBrush(COLORREF(0));
        FillRect(hdc, &rc, white);
        let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(s.hwnd).max(96) as f32 / 96.0;
        let px = |v: f32| (v * scale).round() as i32;
        let text_h = px(56.0);
        let side = (rc.right - px(32.0)).min(rc.bottom - text_h - px(16.0));
        let n = s.qr.size as i32 + 8;
        let m = (side / n).max(1);
        let total = m * n;
        let x0 = (rc.right - total) / 2;
        let y0 = px(8.0);
        for y in 0..s.qr.size {
            for x in 0..s.qr.size {
                if s.qr.get(x, y) {
                    let l = x0 + (x as i32 + 4) * m;
                    let t = y0 + (y as i32 + 4) * m;
                    FillRect(hdc, &RECT { left: l, top: t, right: l + m, bottom: t + m }, black);
                }
            }
        }
        let _ = DeleteObject(white.into());
        let _ = DeleteObject(black.into());
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x0040_4040));
        let old = SelectObject(hdc, s.font.into());
        let mut buf: Vec<u16> = s.text.encode_utf16().collect();
        let mut r = RECT { left: px(16.0), top: y0 + total, right: rc.right - px(16.0), bottom: rc.bottom - px(6.0) };
        DrawTextW(hdc, &mut buf, &mut r, DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(hdc, old);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                OPEN.with(|o| {
                    if let Some(s) = o.borrow().as_ref().filter(|s| s.hwnd == hwnd) {
                        paint(s, hdc);
                    }
                });
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_KEYDOWN if wp.0 == 0x1B => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                OPEN.with(|o| {
                    let mut o = o.borrow_mut();
                    if o.as_ref().is_some_and(|s| s.hwnd == hwnd) {
                        if let Some(s) = o.take() {
                            let _ = DeleteObject(s.font.into());
                        }
                    }
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
