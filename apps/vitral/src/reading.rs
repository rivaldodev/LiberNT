//! Modo leitura: escurece tudo em volta da janela que está na frente, para ler sem distração.
//! Uma única janela preta semitransparente que deixa o mouse passar e fica logo abaixo da
//! janela da frente. Desligado: a janela some e não sobra nada.

use std::cell::Cell;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTLeitura");

thread_local! {
    static WIN: Cell<isize> = const { Cell::new(0) };
    static BRUSH: Cell<isize> = const { Cell::new(0) };
}

pub fn on() -> bool {
    WIN.with(|w| w.get()) != 0
}

/// Liga ou desliga. Devolve se ficou ligado.
pub fn toggle(alpha: u8) -> bool {
    if on() {
        stop();
        return false;
    }
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let brush = CreateSolidBrush(COLORREF(0));
        BRUSH.with(|b| b.set(brush.0 as isize));
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hbrBackground: brush,
            lpszClassName: CLASS,
            ..Default::default()
        });
        let (x, y, w, h) = (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        );
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CLASS,
            w!("Modo leitura — VitralNT"),
            WS_POPUP,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return false;
        };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
        // Fica fora dos prints, como as outras janelas do Vitral.
        let _ = SetWindowDisplayAffinity(hwnd, WINDOW_DISPLAY_AFFINITY(0x11));
        WIN.with(|wn| wn.set(hwnd.0 as isize));
        follow(GetForegroundWindow());
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    log::info!("modo leitura ligado");
    true
}

pub fn stop() {
    let h = WIN.with(|w| w.replace(0));
    if h != 0 {
        unsafe {
            let _ = DestroyWindow(HWND(h as *mut _));
            let _ = UnregisterClassW(CLASS, Some(GetModuleHandleW(None).unwrap_or_default().into()));
            let b = BRUSH.with(|b| b.replace(0));
            if b != 0 {
                let _ = DeleteObject(HBRUSH(b as *mut _).into());
            }
        }
        log::info!("modo leitura desligado");
    }
}

/// A janela da frente mudou: o escuro vai para logo abaixo dela.
pub fn follow(fg: HWND) {
    let h = WIN.with(|w| w.get());
    if h == 0 || fg.0.is_null() || fg.0 as isize == h {
        return;
    }
    unsafe {
        // Área de trabalho, barra ou janelas do próprio Vitral: deixa como está.
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == std::process::id() || !IsWindowVisible(fg).as_bool() {
            return;
        }
        let mut class = [0u16; 32];
        let n = GetClassNameW(fg, &mut class) as usize;
        let c = String::from_utf16_lossy(&class[..n.min(32)]);
        if matches!(c.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd") {
            return;
        }
        // Janela "sempre no topo": o escuro também precisa ser, para ficar logo abaixo dela.
        let top = GetWindowLongW(fg, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
        let me = HWND(h as *mut _);
        if !top {
            let _ = SetWindowPos(me, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        let _ = SetWindowPos(me, Some(fg), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_DISPLAYCHANGE => {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
