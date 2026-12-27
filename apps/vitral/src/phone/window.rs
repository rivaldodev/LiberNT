//! Janela "Conectar o celular": o QR Code com o endereço e a chave, e dois botões.
//! Fica fora dos prints por padrão (o QR Code é a chave).

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::qr::Qr;

const CLASS: PCWSTR = w!("VitralNTCelular");
pub const CMD_NEW_KEY: usize = 1;
pub const CMD_TURN_OFF: usize = 2;

struct State {
    hwnd: HWND,
    owner: HWND,
    qr: Option<Qr>,
    address: String,
    font: HFONT,
    title: HFONT,
    buttons: [HWND; 2],
}

thread_local! {
    static OPEN: RefCell<Option<State>> = const { RefCell::new(None) };
    /// Aparelhos que já conversaram com o PC (mostrados embaixo do QR Code).
    static DEVICES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn set_devices(list: Vec<String>) {
    DEVICES.with(|d| *d.borrow_mut() = list);
    if let Some(h) = OPEN.with(|o| o.borrow().as_ref().map(|s| s.hwnd)) {
        unsafe {
            let _ = InvalidateRect(Some(h), None, true);
        }
    }
}

pub fn close() {
    let hwnd = OPEN.with(|o| o.borrow().as_ref().map(|s| s.hwnd));
    if let Some(h) = hwnd {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

/// Abre (ou atualiza, se já estiver aberta) com o endereço completo, chave incluída.
pub fn show(owner: HWND, url: &str, public: &str, prints: bool) {
    let qr = Qr::encode(url.as_bytes());
    if let Some(h) = OPEN.with(|o| {
        let mut o = o.borrow_mut();
        o.as_mut().map(|s| {
            s.qr = Qr::encode(url.as_bytes());
            s.address = public.to_string();
            s.hwnd
        })
    }) {
        unsafe {
            let _ = InvalidateRect(Some(h), None, true);
            let _ = SetForegroundWindow(h);
        }
        return;
    }
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let fg = GetForegroundWindow();
        let mon = MonitorFromWindow(if fg.is_invalid() { owner } else { fg }, MONITOR_DEFAULTTONEAREST);
        let work = crate::sys::monitor_info(mon).rcWork;
        let scale = crate::sys::monitor_scale(mon);
        let px = |v: f32| (v * scale).round() as i32;
        let (w, h) = (px(420.0), px(640.0));
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("Conectar o celular — VitralNT"),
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
            return;
        };
        if !prints {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        let font = make_font(px(15.0), 400);
        let title = make_font(px(22.0), 600);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let bw = (rc.right - px(48.0)) / 2;
        let by = rc.bottom - px(64.0);
        let button = |text: PCWSTR, x: i32, id: usize| {
            let b = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                x,
                by,
                bw,
                px(42.0),
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(module.into()),
                None,
            )
            .unwrap_or_default();
            SendMessageW(b, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            b
        };
        let buttons = [button(w!("Trocar a chave"), px(16.0), CMD_NEW_KEY), button(w!("Desligar o celular"), px(32.0) + bw, CMD_TURN_OFF)];
        OPEN.with(|o| *o.borrow_mut() = Some(State { hwnd, owner, qr, address: public.to_string(), font, title, buttons }));
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
}

fn make_font(height: i32, weight: i32) -> HFONT {
    unsafe {
        CreateFontW(-height, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"))
    }
}

fn paint(s: &State, hdc: HDC) {
    unsafe {
        let mut rc = RECT::default();
        let _ = GetClientRect(s.hwnd, &mut rc);
        let bg = CreateSolidBrush(COLORREF(0x00_1a_15_12));
        FillRect(hdc, &rc, bg);
        let _ = DeleteObject(bg.into());
        let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(s.hwnd).max(96) as f32 / 96.0;
        let px = |v: f32| (v * scale).round() as i32;
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x00_f6_f1_ee));
        let old = SelectObject(hdc, s.title.into());
        let mut t = RECT { left: px(20.0), top: px(16.0), right: rc.right - px(20.0), bottom: px(50.0) };
        let mut title: Vec<u16> = "Aponte a câmera do celular".encode_utf16().collect();
        DrawTextW(hdc, &mut title, &mut t, DT_LEFT | DT_SINGLELINE | DT_VCENTER);

        // QR Code em branco com margem de 4 módulos.
        if let Some(qr) = &s.qr {
            let side = rc.right - px(80.0);
            let n = qr.size as i32 + 8;
            let m = (side / n).max(1);
            let total = m * n;
            let x0 = (rc.right - total) / 2;
            let y0 = px(64.0);
            let white = CreateSolidBrush(COLORREF(0x00ff_ffff));
            let black = CreateSolidBrush(COLORREF(0x0000_0000));
            FillRect(hdc, &RECT { left: x0, top: y0, right: x0 + total, bottom: y0 + total }, white);
            for y in 0..qr.size {
                for x in 0..qr.size {
                    if qr.get(x, y) {
                        let l = x0 + (x as i32 + 4) * m;
                        let t = y0 + (y as i32 + 4) * m;
                        FillRect(hdc, &RECT { left: l, top: t, right: l + m, bottom: t + m }, black);
                    }
                }
            }
            let _ = DeleteObject(white.into());
            let _ = DeleteObject(black.into());

            SelectObject(hdc, s.font.into());
            SetTextColor(hdc, COLORREF(0x00_b2_a3_9a));
            let devices = DEVICES.with(|d| d.borrow().join(", "));
            let mut text = format!(
                "{}\n{}\n{}\n\n{}",
                vitral_core::i18n::tr("1. Deixe o celular no mesmo Wi-Fi deste computador."),
                vitral_core::i18n::tr("2. Abra a câmera e toque no link que aparecer."),
                vitral_core::i18n::tr("3. Salve a página nos favoritos (ou na tela inicial)."),
                s.address
            );
            if !devices.is_empty() {
                text.push_str(&format!("\n{} {devices}", vitral_core::i18n::tr("Aparelhos conectados:")));
            }
            let mut buf: Vec<u16> = text.encode_utf16().collect();
            let mut r = RECT { left: px(20.0), top: y0 + total + px(14.0), right: rc.right - px(20.0), bottom: rc.bottom - px(72.0) };
            DrawTextW(hdc, &mut buf, &mut r, DT_LEFT | DT_WORDBREAK);
        }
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
            WM_COMMAND => {
                let id = wp.0 & 0xffff;
                if let Some(owner) = OPEN.with(|o| o.borrow().as_ref().map(|s| s.owner)) {
                    let _ = PostMessageW(Some(owner), super::WM_APP_PHONE, WPARAM(id), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 == 0x1B => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                OPEN.with(|o| {
                    if let Some(s) = o.borrow_mut().take() {
                        let _ = DeleteObject(s.font.into());
                        let _ = DeleteObject(s.title.into());
                        let _ = s.buttons;
                    }
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
