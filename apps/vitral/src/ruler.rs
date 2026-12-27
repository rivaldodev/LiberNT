//! Régua de pixels: uma régua por cima de tudo. Arrasta com o mouse, R gira (deitada/em pé),
//! setas movem 1 px (Shift: 10 px), a rodinha muda o comprimento, Esc ou clique direito fecham.
//! Passando o mouse, mostra a distância em pixels desde o começo da régua.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTRegua");
const THICK: i32 = 46;

thread_local! {
    static WIN: Cell<isize> = const { Cell::new(0) };
    static MOUSE: Cell<Option<i32>> = const { Cell::new(None) };
}

fn vertical(hwnd: HWND) -> bool {
    let mut r = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut r);
    }
    r.bottom - r.top > r.right - r.left
}

/// Abre a régua perto do mouse (ou fecha, se já estava aberta).
pub fn toggle() {
    let cur = WIN.with(|w| w.get());
    if cur != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(cur as *mut _));
        }
        return;
    }
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let Ok(h) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            CLASS,
            w!("Régua — VitralNT"),
            WS_POPUP,
            p.x - 300,
            p.y - THICK / 2,
            600,
            THICK,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 225, LWA_ALPHA);
        WIN.with(|w| w.set(h.0 as isize));
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
    }
}

fn paint(hwnd: HWND, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let vert = vertical(hwnd);
        let len = if vert { rc.bottom } else { rc.right };
        // Desenha num bitmap da memória para não piscar.
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, rc.right, rc.bottom);
        let old = SelectObject(mem, bmp.into());
        let bg = CreateSolidBrush(COLORREF(0x0020_2226));
        FillRect(mem, &rc, bg);
        let _ = DeleteObject(bg.into());
        let pen = CreatePen(PS_SOLID, 1, COLORREF(0x00d0_d0d0));
        let old_pen = SelectObject(mem, pen.into());
        let font = CreateFontW(-11, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        let old_font = SelectObject(mem, font.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(0x00d0_d0d0));
        let line = |a: i32, b0: i32, b1: i32| {
            if vert {
                let _ = MoveToEx(mem, b0, a, None);
                let _ = LineTo(mem, b1, a);
            } else {
                let _ = MoveToEx(mem, a, b0, None);
                let _ = LineTo(mem, a, b1);
            }
        };
        let mut i = 0;
        while i < len {
            let t = if i % 50 == 0 { 16 } else if i % 10 == 0 { 10 } else { 5 };
            if i % 2 == 0 {
                line(i, 0, t);
            }
            if i % 50 == 0 && i > 0 {
                let mut s = i.to_string().encode_utf16().collect::<Vec<u16>>();
                let mut r = if vert { RECT { left: 18, top: i - 7, right: THICK, bottom: i + 7 } } else { RECT { left: i - 20, top: 17, right: i + 20, bottom: 31 } };
                DrawTextW(mem, &mut s, &mut r, if vert { DT_LEFT } else { DT_CENTER } | DT_SINGLELINE | DT_VCENTER);
            }
            i += 1;
        }
        if let Some(m) = MOUSE.with(|m| m.get()) {
            let red = CreatePen(PS_SOLID, 1, COLORREF(0x004c_4cff));
            let p0 = SelectObject(mem, red.into());
            line(m, 0, THICK);
            SelectObject(mem, p0);
            let _ = DeleteObject(red.into());
            SetTextColor(mem, COLORREF(0x00ff_ffff));
            let mut s = format!("{m} px").encode_utf16().collect::<Vec<u16>>();
            let mut r = if vert { RECT { left: 2, top: m + 4, right: THICK, bottom: m + 20 } } else { RECT { left: m + 5, top: 30, right: m + 80, bottom: THICK } };
            DrawTextW(mem, &mut s, &mut r, DT_LEFT | DT_SINGLELINE);
        }
        let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old_font);
        SelectObject(mem, old_pen);
        SelectObject(mem, old);
        let _ = DeleteObject(font.into());
        let _ = DeleteObject(pen.into());
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
    }
}

fn nudge(hwnd: HWND, dx: i32, dy: i32) {
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let _ = SetWindowPos(hwnd, None, r.left + dx, r.top + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                paint(hwnd, hdc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
                MOUSE.with(|m| m.set(Some(if vertical(hwnd) { y } else { x })));
                let mut t = windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT>() as u32,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut t);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            0x02A3 /* WM_MOUSELEAVE */ => {
                MOUSE.with(|m| m.set(None));
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            // Arrastar segurando o botão esquerdo.
            WM_LBUTTONDOWN => {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let up = ((wp.0 >> 16) as u16 as i16) > 0;
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let vert = vertical(hwnd);
                let len = if vert { r.bottom - r.top } else { r.right - r.left };
                let n = (len + if up { 100 } else { -100 }).clamp(200, 4000);
                let (w, h) = if vert { (THICK, n) } else { (n, THICK) };
                let _ = SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let step = if windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10) < 0 { 10 } else { 1 };
                match wp.0 {
                    0x1B => {
                        let _ = DestroyWindow(hwnd);
                    }
                    0x52 => {
                        // R: gira em volta do começo da régua.
                        let mut r = RECT::default();
                        let _ = GetWindowRect(hwnd, &mut r);
                        let (w, h) = (r.right - r.left, r.bottom - r.top);
                        let _ = SetWindowPos(hwnd, None, 0, 0, h, w, SWP_NOMOVE | SWP_NOZORDER);
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                    0x25 => nudge(hwnd, -step, 0),
                    0x27 => nudge(hwnd, step, 0),
                    0x26 => nudge(hwnd, 0, -step),
                    0x28 => nudge(hwnd, 0, step),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                WIN.with(|w| w.set(0));
                MOUSE.with(|m| m.set(None));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
