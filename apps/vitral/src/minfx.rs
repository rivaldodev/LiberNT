//! Efeito de minimizar: uma miniatura ao vivo da janela encolhe e voa até o ícone dela no dock.
//!
//! Quem desenha a miniatura é o próprio Windows (DWM): não copiamos pixels, então o custo de
//! memória é quase zero e só existe durante a animação (~0,3 s). Cada animação roda numa
//! thread curta com uma janela transparente própria, que some no fim.

use std::sync::Once;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
    DwmFlush, DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::w;

const DURATION: Duration = Duration::from_millis(300);

/// A animação de minimizar do Windows está ligada? Ela já voa até o ícone do dock (o dock
/// informa onde ele está), nos dois sentidos. Aí o nosso efeito viraria uma segunda janela
/// voando atrasada por cima: ele só entra quando a do Windows está desligada.
pub fn native_animation() -> bool {
    let mut ai = ANIMATIONINFO { cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32, iMinAnimate: 0 };
    unsafe {
        SystemParametersInfoW(SPI_GETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut core::ffi::c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
            && ai.iMinAnimate != 0
    }
}

/// Liga ou desliga a animação do Windows só na memória: nada é gravado nas configurações dele.
pub fn set_native_animation(on: bool) {
    let mut ai = ANIMATIONINFO { cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32, iMinAnimate: on as i32 };
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut core::ffi::c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

/// Onde a janela (já minimizada) estava na tela: o lugar para onde ela volta ao restaurar.
pub fn restored_rect(h: HWND) -> Option<RECT> {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromRect};
    unsafe {
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        GetWindowPlacement(h, &mut wp).ok()?;
        let mut r = wp.rcNormalPosition;
        let info = |m| {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            GetMonitorInfoW(m, &mut mi).as_bool().then_some(mi)
        };
        // Vem em coordenadas da área de trabalho (que descontam as barras); janelas de ferramenta já vêm na tela.
        if GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0 {
            if let Some(mi) = info(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY)) {
                let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
                r = RECT { left: r.left + dx, top: r.top + dy, right: r.right + dx, bottom: r.bottom + dy };
            }
        }
        // Estava maximizada: ocupava a área de trabalho do monitor dela.
        if wp.flags.0 & WPF_RESTORETOMAXIMIZED.0 != 0 {
            r = info(MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST))?.rcWork;
        }
        Some(r)
    }
}

/// Toca o efeito: `src` é a janela que está minimizando, `from` onde ela estava e `to` o ícone.
pub fn play(src: HWND, from: RECT, to: RECT) {
    if from.right - from.left < 40 || from.bottom - from.top < 40 || from.left <= -30000 {
        return;
    }
    let src = src.0 as isize;
    let _ = std::thread::Builder::new().name("efeito-minimizar".into()).stack_size(64 * 1024).spawn(move || unsafe {
        run(HWND(src as *mut _), from, to);
    });
}

unsafe fn run(src: HWND, from: RECT, to: RECT) {
    static CLASS: Once = Once::new();
    let Ok(hinst) = (unsafe { GetModuleHandleW(None) }) else { return };
    let hinst: HINSTANCE = hinst.into();
    CLASS.call_once(|| unsafe {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            lpszClassName: w!("VitralNTMinimizar"),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
    // O ícone guarda a proporção da janela.
    let (fw, fh) = ((from.right - from.left) as f32, (from.bottom - from.top) as f32);
    let (iw, ih) = ((to.right - to.left) as f32, (to.bottom - to.top) as f32);
    let k = (iw / fw).min(ih / fh);
    let (cx, cy) = ((to.left + to.right) as f32 * 0.5, (to.top + to.bottom) as f32 * 0.5);
    let end = [cx - fw * k * 0.5, cy - fh * k * 0.5, cx + fw * k * 0.5, cy + fh * k * 0.5];
    let start = [from.left as f32, from.top as f32, from.right as f32, from.bottom as f32];
    // A janela do efeito cobre o caminho todo.
    let ux = from.left.min(end[0] as i32);
    let uy = from.top.min(end[1] as i32);
    let ur = from.right.max(end[2] as i32 + 1);
    let ub = from.bottom.max(end[3] as i32 + 1);
    // Camada + transparente: o mouse atravessa a janela do efeito. Sem isso ela fica por cima
    // do dock durante a animação, o dock acha que o mouse saiu e os ícones encolhem e crescem.
    let host = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            w!("VitralNTMinimizar"),
            w!(""),
            WS_POPUP,
            ux,
            uy,
            ur - ux,
            ub - uy,
            None,
            None,
            Some(hinst),
            None,
        )
    };
    let Ok(host) = host else { return };
    unsafe {
        let _ = SetLayeredWindowAttributes(host, COLORREF(0), 255, LWA_ALPHA);
    }
    let Ok(thumb) = (unsafe { DwmRegisterThumbnail(host, src) }) else {
        unsafe {
            let _ = DestroyWindow(host);
        }
        return;
    };
    unsafe {
        let _ = ShowWindow(host, SW_SHOWNOACTIVATE);
    }
    let t0 = Instant::now();
    let mut was_iconic = false;
    loop {
        // Restaurada (ou fechada) no meio do voo: para na hora, senão a miniatura segue
        // indo para o dock enquanto a janela já voltou.
        unsafe {
            if !IsWindow(Some(src)).as_bool() {
                break;
            }
            if IsIconic(src).as_bool() {
                was_iconic = true;
            } else if was_iconic {
                break;
            }
        }
        let t = (t0.elapsed().as_secs_f32() / DURATION.as_secs_f32()).min(1.0);
        // Começa devagar e acelera para o ícone.
        let e = t * t * (3.0 - 2.0 * t) * 0.35 + t * t * 0.65;
        let r: Vec<f32> = (0..4).map(|i| start[i] + (end[i] - start[i]) * e).collect();
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: RECT { left: r[0] as i32 - ux, top: r[1] as i32 - uy, right: r[2] as i32 - ux, bottom: r[3] as i32 - uy },
            opacity: (255.0 * (1.0 - t.powi(3) * 0.9)) as u8,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
            ..Default::default()
        };
        unsafe {
            let _ = DwmUpdateThumbnailProperties(thumb, &props);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = DispatchMessageW(&msg);
            }
            if DwmFlush().is_err() {
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        if t >= 1.0 {
            break;
        }
    }
    unsafe {
        let _ = DwmUnregisterThumbnail(thumb);
        let _ = DestroyWindow(host);
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}
