use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_COLOR_F};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_ROUNDED_RECT, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO, MonitorFromPoint, MonitorFromWindow, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{POWERBROADCAST_SETTING, RegisterPowerSettingNotification};
use windows::Win32::System::SystemServices::GUID_POWER_SAVING_STATUS;
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObjectEx};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, ReleaseCapture, SetCapture, TME_LEAVE,
    TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{Interface, PCWSTR, w};

use vitral_core::process_stats::{self, CpuMeter};
use vitral_glass::capture::{BackendKind, Capture};
use vitral_glass::{GlassParams, GlassRenderer, Quality, ShapeRect, WM_APP_CAPTURE};
use vitral_render::{Gpu, Surface, wide};

use crate::dock::Dock;
use crate::options::Options;

const WIN_W_DIP: f32 = 880.0;
const WIN_H_DIP: f32 = 230.0;

const WM_MOUSELEAVE_: u32 = 0x02A3;
const TIMER_HUD: usize = 1;
const TIMER_FULLSCREEN: usize = 2;
const TIMER_QUIT: usize = 3;
const TIMER_SELFTEST: usize = 4;

const HK_Q1: i32 = 1;
const HK_Q2: i32 = 2;
const HK_Q3: i32 = 3;
const HK_Q4: i32 = 4;
const HK_BACKEND: i32 = 5;
const HK_HUD: i32 = 6;
const HK_PRINT: i32 = 7;
const HK_LIGHTS: i32 = 8;
const HK_MONITOR: i32 = 9;
const HK_QUIT: i32 = 10;

static APP: AtomicPtr<App> = AtomicPtr::new(std::ptr::null_mut());

fn app<'a>() -> Option<&'a mut App> {
    let p = APP.load(Ordering::Relaxed);
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

/// Recursos de desenho que dependem da placa de vídeo.
struct Gfx {
    gpu: Gpu,
    surface: Surface,
    glass: GlassRenderer,
    brush: ID2D1SolidColorBrush,
    text: IDWriteTextFormat,
}

struct Stats {
    frames: u64,
    bg_updates: u64,
    window_frames: u64,
    window_bg: u64,
    fps: f64,
    bg_per_s: f64,
    cap_per_s: f64,
    last_cap_frames: u64,
    last_sample: Instant,
}

pub struct App {
    hwnd: HWND,
    hmon: HMONITOR,
    opts: Options,
    gfx: Option<Gfx>,
    capture: Option<Capture>,
    capture_error: Option<String>,
    backend: BackendKind,
    quality: Quality,
    params: GlassParams,
    light_preset: usize,
    dock: Dock,
    cursor: Option<(f32, f32)>,
    tracking: bool,
    dragging: Option<POINT>,
    hud: bool,
    hud_text: String,
    print_visible: bool,
    hidden_fullscreen: bool,
    battery_saver: bool,
    dirty: bool,
    bg_dirty: bool,
    last_bg_update: Instant,
    last_frame: Instant,
    scale: f32,
    win_rect: RECT,
    stats: Stats,
    cpu: CpuMeter,
    start: Instant,
    first_present_logged: bool,
    /// Atualização extra do fundo pouco depois de uma sequência de quadros, para
    /// pegar mudanças atrás da janela que foram ignoradas como "nossas".
    settle_at: Option<Instant>,
    settle_frame: bool,
    anim_t: f32,
    exit_code: i32,
    selftest_relevant_start: u64,
}

fn monitors() -> Vec<HMONITOR> {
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

fn monitor_info(h: HMONITOR) -> MONITORINFO {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(h, &mut mi);
    }
    mi
}

/// Posição da janela: centralizada na parte de baixo da área útil do monitor.
fn place_on(hmon: HMONITOR, scale: f32) -> RECT {
    let work = monitor_info(hmon).rcWork;
    let w = (WIN_W_DIP * scale).round() as i32;
    let h = (WIN_H_DIP * scale).round() as i32;
    let cx = (work.left + work.right) / 2;
    RECT { left: cx - w / 2, top: work.bottom - h, right: cx - w / 2 + w, bottom: work.bottom }
}

pub fn run(opts: Options, start: Instant) -> i32 {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let class = w!("VitralNTGlassLab");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let all = monitors();
        let hmon = match opts.monitor {
            Some(i) if i < all.len() => all[i],
            _ => MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY),
        };
        log::info!("{} monitor(es); usando {:?} {:?}", all.len(), hmon, monitor_info(hmon).rcMonitor);
        let r = place_on(hmon, 1.0);
        let hwnd = match CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!("VitralNT - Laboratório do Vidro"),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log::error!("não deu para criar a janela: {e}");
                return 1;
            }
        };

        // Escala real do monitor (Per-Monitor V2) e posição final.
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let r = place_on(hmon, scale);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOACTIVATE,
        );

        match SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
            Ok(()) => log::info!("janela excluída da captura (WDA_EXCLUDEFROMCAPTURE)"),
            Err(e) => log::warn!("WDA_EXCLUDEFROMCAPTURE indisponível: {e}"),
        }

        let backend = opts.backend.unwrap_or_else(BackendKind::auto);
        let quality = if opts.selftest { Quality::Alto } else { opts.quality };
        let app = Box::new(App {
            hwnd,
            hmon,
            hud: opts.hud,
            opts: opts.clone(),
            gfx: None,
            capture: None,
            capture_error: None,
            backend,
            quality,
            params: GlassParams::default(),
            light_preset: 0,
            dock: Dock::new(),
            cursor: None,
            tracking: false,
            dragging: None,
            hud_text: String::new(),
            print_visible: false,
            hidden_fullscreen: false,
            battery_saver: false,
            dirty: true,
            bg_dirty: true,
            last_bg_update: Instant::now() - Duration::from_secs(1),
            last_frame: Instant::now(),
            scale,
            win_rect: r,
            stats: Stats {
                frames: 0,
                bg_updates: 0,
                window_frames: 0,
                window_bg: 0,
                fps: 0.0,
                bg_per_s: 0.0,
                cap_per_s: 0.0,
                last_cap_frames: 0,
                last_sample: Instant::now(),
            },
            cpu: CpuMeter::new(),
            start,
            first_present_logged: false,
            settle_at: None,
            settle_frame: false,
            anim_t: 0.0,
            exit_code: 0,
            selftest_relevant_start: 0,
        });
        APP.store(Box::into_raw(app), Ordering::Relaxed);
        let app = self::app().unwrap();

        if let Err(e) = app.init_graphics() {
            log::error!("falha ao iniciar a parte gráfica: {e}");
            return 1;
        }
        app.register_hotkeys();
        let _ = SetTimer(Some(hwnd), TIMER_FULLSCREEN, 2000, None);
        if app.hud {
            let _ = SetTimer(Some(hwnd), TIMER_HUD, 1000, None);
        }
        if let Some(s) = app.opts.quit_after {
            let _ = SetTimer(Some(hwnd), TIMER_QUIT, (s * 1000.0) as u32, None);
        }
        if app.opts.selftest {
            let _ = SetTimer(Some(hwnd), TIMER_SELFTEST, 1500, None);
        }
        let _ = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        if let Err(e) = RegisterPowerSettingNotification(
            HANDLE(hwnd.0),
            &GUID_POWER_SAVING_STATUS,
            DEVICE_NOTIFY_WINDOW_HANDLE,
        ) {
            log::warn!("sem aviso de economia de bateria: {e}");
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);

        main_loop()
    }
}

fn main_loop() -> i32 {
    let mut msg = MSG::default();
    loop {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    let code = app().map(|a| a.finish()).unwrap_or(0);
                    return code;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let Some(app) = app() else { return 1 };
            match app.next_action(Instant::now()) {
                Action::Render => {
                    if let Some(g) = &app.gfx {
                        let _ = WaitForSingleObjectEx(g.surface.waitable(), 100, true);
                    }
                    app.frame();
                }
                Action::WaitMs(ms) => {
                    MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
                Action::Idle => {
                    MsgWaitForMultipleObjectsEx(None, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
            }
        }
    }
}

enum Action {
    Render,
    WaitMs(u32),
    Idle,
}

impl App {
    fn live(&self) -> bool {
        self.quality.uses_capture() && !self.print_visible && !self.battery_saver && !self.hidden_fullscreen
    }

    fn effective_quality(&self) -> Quality {
        if self.live() { self.quality } else { Quality::Economia }
    }

    fn init_graphics(&mut self) -> windows_core::Result<()> {
        self.capture = None;
        self.gfx = None;
        self.hmon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut rc = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rc)? };
        self.win_rect = rc;
        let gpu = Gpu::for_monitor(self.hmon)?;
        let surface = Surface::new(&gpu, self.hwnd, (rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32)?;
        let glass = GlassRenderer::new(&gpu)?;
        let brush = unsafe { gpu.d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)? };
        let text = self.make_text_format(&gpu)?;
        self.gfx = Some(Gfx { gpu, surface, glass, brush, text });
        self.update_capture();
        self.bg_dirty = true;
        self.dirty = true;
        Ok(())
    }

    fn make_text_format(&self, gpu: &Gpu) -> windows_core::Result<IDWriteTextFormat> {
        unsafe {
            gpu.dwrite.CreateTextFormat(
                w!("Segoe UI"),
                None,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                12.0 * self.scale,
                w!("pt-BR"),
            )
        }
    }

    /// Liga ou desliga a captura conforme o estado (qualidade, prints, bateria, tela cheia).
    fn update_capture(&mut self) {
        let want = self.live();
        let have = self.capture.as_ref().map(|c| c.kind());
        if want && have == Some(self.backend) {
            return;
        }
        self.capture = None;
        if !want {
            if let Some(g) = &mut self.gfx {
                g.glass.release_background();
            }
            return;
        }
        let Some(g) = &self.gfx else { return };
        match Capture::start(self.backend, &g.gpu, self.hmon, self.hwnd) {
            Ok(c) => {
                c.set_regions(&[self.win_rect]);
                self.capture = Some(c);
                self.capture_error = None;
            }
            Err(e) => {
                log::warn!("captura {} falhou neste monitor: {e}; usando vidro estático", self.backend.label());
                self.capture_error = Some(e.message());
            }
        }
        self.bg_dirty = true;
        self.dirty = true;
    }

    fn register_hotkeys(&self) {
        let m = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        let keys = [
            (HK_Q1, '1'),
            (HK_Q2, '2'),
            (HK_Q3, '3'),
            (HK_Q4, '4'),
            (HK_BACKEND, 'B'),
            (HK_HUD, 'H'),
            (HK_PRINT, 'P'),
            (HK_LIGHTS, 'L'),
            (HK_MONITOR, 'M'),
            (HK_QUIT, 'Q'),
        ];
        for (id, k) in keys {
            if let Err(e) = unsafe { RegisterHotKey(Some(self.hwnd), id, m, k as u32) } {
                log::warn!("atalho Ctrl+Alt+Shift+{k} indisponível: {e}");
            }
        }
    }

    fn next_action(&self, now: Instant) -> Action {
        if self.hidden_fullscreen || self.gfx.is_none() {
            return Action::Idle;
        }
        if self.dirty || self.dock.is_animating() || self.opts.animate {
            return Action::Render;
        }
        if let (Some(t), Some(_)) = (self.settle_at, &self.capture) {
            if now >= t {
                return Action::Render;
            }
            if !self.bg_dirty {
                return Action::WaitMs((t - now).as_millis().max(1) as u32);
            }
        }
        if self.bg_dirty && self.capture.is_some() {
            let min = Duration::from_millis(self.quality.min_capture_interval_ms());
            let since = now.duration_since(self.last_bg_update);
            if since >= min {
                return Action::Render;
            }
            return Action::WaitMs((min - since).as_millis().max(1) as u32);
        }
        Action::Idle
    }

    fn frame(&mut self) {
        let now = Instant::now();
        if self.settle_at.is_some_and(|t| now >= t) {
            self.settle_at = None;
            self.settle_frame = true;
            self.bg_dirty = true;
        }
        let dt = now.duration_since(self.last_frame).as_secs_f32().clamp(1.0 / 240.0, 1.0 / 30.0);
        self.last_frame = now;
        let (w, h) = self.client_size();
        if self.opts.animate {
            self.anim_t += dt;
            let x = w * 0.5 + (self.anim_t * 1.3).sin() * w * 0.33;
            let y = h - 50.0 * self.scale;
            self.cursor = Some((x, y));
            self.dock.set_cursor(self.cursor, w, h, self.scale);
        }
        self.dock.step(dt);
        if let Err(e) = self.render() {
            if e.code() == DXGI_ERROR_DEVICE_REMOVED || e.code() == DXGI_ERROR_DEVICE_RESET {
                log::warn!("placa de vídeo reiniciou; recriando tudo");
                if let Err(e) = self.init_graphics() {
                    log::error!("não deu para recriar a parte gráfica: {e}");
                }
            } else {
                log::warn!("erro ao desenhar: {e}");
            }
        }
        self.dirty = false;
    }

    fn client_size(&self) -> (f32, f32) {
        ((self.win_rect.right - self.win_rect.left) as f32, (self.win_rect.bottom - self.win_rect.top) as f32)
    }

    fn render(&mut self) -> windows_core::Result<()> {
        let live = self.live();
        let quality = self.effective_quality();
        let (w, h) = self.client_size();
        let Some(g) = self.gfx.as_mut() else { return Ok(()) };

        if live && self.bg_dirty {
            if let Some(cap) = &self.capture {
                if let Some((srv, mapping)) = cap.mirror() {
                    let mon = mapping.monitor;
                    let r = self.win_rect;
                    let region = RECT {
                        left: r.left.max(mon.left),
                        top: r.top.max(mon.top),
                        right: r.right.min(mon.right),
                        bottom: r.bottom.min(mon.bottom),
                    };
                    if region.right > region.left && region.bottom > region.top {
                        g.glass.update_background(&g.gpu, &srv, &mapping, region, quality)?;
                        self.stats.bg_updates += 1;
                    }
                    self.bg_dirty = false;
                    self.last_bg_update = Instant::now();
                }
            }
        }

        let layout = self.dock.layout(w, h, self.scale);
        let shape = if self.opts.plain {
            ShapeRect { x: 40.0 * self.scale, y: 40.0 * self.scale, w: w - 80.0 * self.scale, h: h - 80.0 * self.scale }
        } else {
            layout.pill
        };
        g.glass.composite(
            &g.gpu,
            g.surface.rtv(),
            g.surface.width,
            g.surface.height,
            (self.win_rect.left, self.win_rect.top),
            shape,
            if self.opts.animate { None } else { self.cursor },
            &self.params,
            live,
            self.scale,
        );

        let d2d = &g.gpu.d2d;
        unsafe {
            d2d.SetTarget(g.surface.d2d_target());
            d2d.BeginDraw();
            let color = |r: f32, gg: f32, b: f32, a: f32| D2D1_COLOR_F { r, g: gg, b, a };
            if self.opts.selftest {
                g.brush.SetColor(&color(1.0, 0.0, 1.0, 1.0));
                d2d.FillRectangle(
                    &D2D_RECT_F { left: shape.x, top: shape.y, right: shape.x + shape.w, bottom: shape.y + shape.h },
                    &g.brush,
                );
            } else if !self.opts.plain {
                for icon in &layout.icons {
                    let rr = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { left: icon.x, top: icon.y, right: icon.x + icon.size, bottom: icon.y + icon.size },
                        radiusX: icon.size * 0.24,
                        radiusY: icon.size * 0.24,
                    };
                    g.brush.SetColor(&color(icon.color[0], icon.color[1], icon.color[2], 1.0));
                    d2d.FillRoundedRectangle(&rr, &g.brush);
                    let top = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F { bottom: icon.y + icon.size * 0.5, ..rr.rect },
                        ..rr
                    };
                    g.brush.SetColor(&color(1.0, 1.0, 1.0, 0.16));
                    d2d.FillRoundedRectangle(&top, &g.brush);
                    if icon.running {
                        g.brush.SetColor(&color(1.0, 1.0, 1.0, 0.85));
                        let r = 2.2 * self.scale;
                        d2d.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: windows_numerics::Vector2 {
                                    x: icon.x + icon.size * 0.5,
                                    y: layout.pill.y + layout.pill.h - 5.0 * self.scale,
                                },
                                radiusX: r,
                                radiusY: r,
                            },
                            &g.brush,
                        );
                    }
                }
            }
            if self.hud && !self.hud_text.is_empty() {
                let box_ = D2D_RECT_F {
                    left: 8.0 * self.scale,
                    top: 8.0 * self.scale,
                    right: w - 8.0 * self.scale,
                    bottom: 62.0 * self.scale,
                };
                g.brush.SetColor(&color(0.0, 0.0, 0.0, 0.55));
                d2d.FillRoundedRectangle(
                    &D2D1_ROUNDED_RECT { rect: box_, radiusX: 8.0 * self.scale, radiusY: 8.0 * self.scale },
                    &g.brush,
                );
                g.brush.SetColor(&color(1.0, 1.0, 1.0, 0.95));
                let text = wide(&self.hud_text);
                let inner = D2D_RECT_F {
                    left: box_.left + 10.0 * self.scale,
                    top: box_.top + 6.0 * self.scale,
                    right: box_.right - 10.0 * self.scale,
                    bottom: box_.bottom,
                };
                d2d.DrawText(&text, &g.text, &inner, &g.brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
            }
            let end = d2d.EndDraw(None, None);
            d2d.SetTarget(None);
            end?;
        }

        g.surface.present()?;
        if let Some(c) = &self.capture {
            c.note_present();
            if self.settle_frame {
                self.settle_frame = false;
            } else {
                self.settle_at = Some(Instant::now() + Duration::from_millis(250));
            }
        }
        self.stats.frames += 1;
        if !self.first_present_logged {
            self.first_present_logged = true;
            log::info!("primeiro quadro na tela em {} ms desde o início", self.start.elapsed().as_millis());
        }
        Ok(())
    }

    fn on_window_moved(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rc);
        }
        let resized = (rc.right - rc.left) != (self.win_rect.right - self.win_rect.left)
            || (rc.bottom - rc.top) != (self.win_rect.bottom - self.win_rect.top);
        self.win_rect = rc;
        let hmon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        if hmon != self.hmon && self.gfx.is_some() {
            log::info!("janela mudou de monitor; recriando GPU e captura");
            if let Err(e) = self.init_graphics() {
                log::error!("falha ao trocar de monitor: {e}");
            }
            return;
        }
        if resized {
            if let Some(g) = &mut self.gfx {
                let _ = g.surface.resize(&g.gpu, (rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32);
            }
        }
        if let Some(c) = &self.capture {
            c.set_regions(&[rc]);
        }
        let (w, h) = self.client_size();
        self.dock.set_cursor(self.cursor, w, h, self.scale);
        self.bg_dirty = true;
        self.dirty = true;
    }

    fn update_hud(&mut self) {
        let now = Instant::now();
        let secs = now.duration_since(self.stats.last_sample).as_secs_f64().max(0.001);
        self.stats.fps = (self.stats.frames - self.stats.window_frames) as f64 / secs;
        self.stats.bg_per_s = (self.stats.bg_updates - self.stats.window_bg) as f64 / secs;
        let cap = self.capture.as_ref().map(|c| c.stats().frames).unwrap_or(0);
        self.stats.cap_per_s = cap.saturating_sub(self.stats.last_cap_frames) as f64 / secs;
        self.stats.last_cap_frames = cap;
        self.stats.window_frames = self.stats.frames;
        self.stats.window_bg = self.stats.bg_updates;
        self.stats.last_sample = now;

        let mem = process_stats::memory();
        let cpu = self.cpu.sample();
        let gpu_mem = self.gfx.as_ref().map(|g| g.gpu.mem.get()).unwrap_or(0)
            + self.capture.as_ref().map(|c| c.mirror_bytes()).unwrap_or(0);
        let mb = |b: i64| b as f64 / (1024.0 * 1024.0);
        let source = match (&self.capture, &self.capture_error) {
            (Some(c), _) => c.kind().label().to_string(),
            (None, Some(_)) => "captura falhou".into(),
            (None, None) => "sem captura".into(),
        };
        self.hud_text = format!(
            "{} · {} · placa: {}\nRAM privada {:.1} MB · heap {:.2} MB · GPU nossa {:.1} MB · CPU {:.2}% · {:.0} q/s · fundo {:.0}/s · captura {:.0}/s",
            source,
            self.effective_quality().label(),
            self.gfx.as_ref().map(|g| g.gpu.adapter_name.as_str()).unwrap_or("-"),
            mb(mem.private_working_set as i64),
            mb(vitral_core::alloc::heap_current() as i64),
            mb(gpu_mem),
            cpu,
            self.stats.fps,
            self.stats.bg_per_s,
            self.stats.cap_per_s,
        );
        self.dirty = true;
    }

    fn check_fullscreen(&mut self) {
        let fs = unsafe { is_fullscreen_on(self.hmon, self.hwnd) };
        if fs != self.hidden_fullscreen {
            log::info!("tela cheia {}: {} o vidro", if fs { "detectada" } else { "terminou" }, if fs { "pausando" } else { "voltando" });
            self.hidden_fullscreen = fs;
            unsafe {
                let _ = ShowWindow(self.hwnd, if fs { SW_HIDE } else { SW_SHOWNOACTIVATE });
            }
            self.update_capture();
        }
    }

    fn selftest(&mut self) {
        let Some(cap) = &self.capture else {
            log::error!("AUTOTESTE: sem captura ({:?})", self.capture_error);
            self.exit_code = 3;
            unsafe { PostQuitMessage(3) };
            return;
        };
        let Some(g) = &self.gfx else { return };
        let Some((srv, mapping)) = cap.mirror() else {
            log::error!("AUTOTESTE: a captura não entregou nenhum quadro");
            self.exit_code = 3;
            unsafe { PostQuitMessage(3) };
            return;
        };
        // Pixel no meio da forma pintada de magenta.
        let (w, h) = self.client_size();
        let l = self.dock.layout(w, h, self.scale);
        let cx = self.win_rect.left as f32 + l.pill.x + l.pill.w * 0.5 - mapping.monitor.left as f32;
        let cy = self.win_rect.top as f32 + l.pill.y + l.pill.h * 0.5 - mapping.monitor.top as f32;
        let (mx, my) = mapping.to_mirror(cx, cy);
        let px = unsafe { read_pixel(g, &srv, mx as u32, my as u32) };
        let rel = cap.stats().relevant;
        match px {
            Ok([b, gg, r, _]) => {
                let magenta = r > 200 && b > 200 && gg < 60;
                if magenta {
                    log::error!("AUTOTESTE {}: FALHOU — a janela aparece na captura (pixel BGR {b},{gg},{r})", cap.kind().label());
                    self.exit_code = 2;
                } else {
                    log::info!("AUTOTESTE {}: OK — a janela NÃO aparece na captura (pixel BGR {b},{gg},{r})", cap.kind().label());
                }
            }
            Err(e) => {
                log::error!("AUTOTESTE: erro ao ler o pixel: {e}");
                self.exit_code = 3;
            }
        }
        // Alinhamento: pixels logo acima da janela devem ser iguais na captura e na tela.
        let mut ok = 0;
        let mut tried = 0;
        let r = self.win_rect;
        let ww = (r.right - r.left) as f32;
        for fx in [0.1f32, 0.5, 0.9] {
            let sx = r.left + (ww * fx) as i32;
            let sy = r.top - 30;
            let m = mapping.monitor;
            if sx < m.left || sx >= m.right || sy < m.top || sy >= m.bottom {
                continue;
            }
            tried += 1;
            let screen = unsafe { screen_pixel(sx, sy) };
            let (mx, my) = mapping.to_mirror((sx - m.left) as f32, (sy - m.top) as f32);
            let cap_px = unsafe { read_pixel(g, &srv, mx as u32, my as u32) };
            if let Ok([b, gg, rr, _]) = cap_px {
                let same = (screen[0] as i32 - rr as i32).abs() <= 24
                    && (screen[1] as i32 - gg as i32).abs() <= 24
                    && (screen[2] as i32 - b as i32).abs() <= 24;
                log::info!(
                    "AUTOTESTE alinhamento ({sx},{sy}): tela RGB {:?}, captura RGB [{rr}, {gg}, {b}] → {}",
                    screen,
                    if same { "igual" } else { "diferente" }
                );
                if same {
                    ok += 1;
                }
            }
        }
        if tried > 0 && ok * 2 < tried + 1 {
            log::error!("AUTOTESTE: captura desalinhada da tela ({ok}/{tried} pontos iguais)");
            if self.exit_code == 0 {
                self.exit_code = 5;
            }
        }
        log::info!("AUTOTESTE: quadros relevantes desde o início: {rel}");
        self.selftest_relevant_start = rel;
        // Fica parado 3 s para ver se a captura entra em laço consigo mesma.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SELFTEST);
            let _ = SetTimer(Some(self.hwnd), TIMER_SELFTEST + 100, 3000, None);
        }
    }

    fn selftest_loop_check(&mut self) {
        let rel = self.capture.as_ref().map(|c| c.stats().relevant).unwrap_or(0);
        let per_s = (rel - self.selftest_relevant_start) as f64 / 3.0;
        if per_s > 10.0 {
            log::error!("AUTOTESTE: laço de captura detectado ({per_s:.0} quadros relevantes/s parado)");
            if self.exit_code == 0 {
                self.exit_code = 4;
            }
        } else {
            log::info!("AUTOTESTE: sem laço de captura ({per_s:.1} quadros relevantes/s parado)");
        }
        unsafe { PostQuitMessage(self.exit_code) };
    }

    /// Grava o resumo no log e devolve o código de saída.
    fn finish(&mut self) -> i32 {
        let mem = process_stats::memory();
        let cap = self.capture.as_ref().map(|c| c.stats()).unwrap_or_default();
        log::info!(
            "RESUMO: RAM privada {:.1} MB, working set {:.1} MB, commit {:.1} MB, heap Rust {:.0} KB (pico {:.0} KB), GPU nossa {:.1} MB, quadros {}, fundos {}, captura {} quadros ({} relevantes, {} nossos ignorados), {:.0} s",
            mem.private_working_set as f64 / 1048576.0,
            mem.working_set as f64 / 1048576.0,
            mem.private_commit as f64 / 1048576.0,
            vitral_core::alloc::heap_current() as f64 / 1024.0,
            vitral_core::alloc::heap_peak() as f64 / 1024.0,
            (self.gfx.as_ref().map(|g| g.gpu.mem.get()).unwrap_or(0)
                + self.capture.as_ref().map(|c| c.mirror_bytes()).unwrap_or(0)) as f64
                / 1048576.0,
            self.stats.frames,
            self.stats.bg_updates,
            cap.frames,
            cap.relevant,
            cap.self_skipped,
            self.start.elapsed().as_secs_f64(),
        );
        self.capture = None;
        self.gfx = None;
        self.exit_code
    }

    fn on_hotkey(&mut self, id: i32) {
        match id {
            HK_Q1 | HK_Q2 | HK_Q3 | HK_Q4 => {
                self.quality = [Quality::Baixo, Quality::Medio, Quality::Alto, Quality::Economia][(id - 1) as usize];
                log::info!("qualidade: {}", self.quality.label());
                if let Some(g) = &mut self.gfx {
                    g.glass.release_background();
                }
                self.update_capture();
            }
            HK_BACKEND => {
                self.backend = match self.backend {
                    BackendKind::Dda => BackendKind::Wgc,
                    BackendKind::Wgc => BackendKind::Dda,
                };
                log::info!("captura: {}", self.backend.label());
                self.capture = None;
                self.update_capture();
            }
            HK_HUD => {
                self.hud = !self.hud;
                unsafe {
                    if self.hud {
                        let _ = SetTimer(Some(self.hwnd), TIMER_HUD, 1000, None);
                    } else {
                        let _ = KillTimer(Some(self.hwnd), TIMER_HUD);
                    }
                }
                if self.hud {
                    self.update_hud();
                }
            }
            HK_PRINT => {
                self.print_visible = !self.print_visible;
                let aff = if self.print_visible { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE };
                unsafe {
                    let _ = SetWindowDisplayAffinity(self.hwnd, aff);
                }
                log::info!("aparecer nos prints: {}", self.print_visible);
                self.update_capture();
            }
            HK_LIGHTS => {
                let presets = GlassParams::light_presets();
                self.light_preset = (self.light_preset + 1) % presets.len();
                (self.params.light1, self.params.light2) = presets[self.light_preset];
            }
            HK_MONITOR => {
                let all = monitors();
                if let Some(pos) = all.iter().position(|&m| m == self.hmon) {
                    let next = all[(pos + 1) % all.len()];
                    let r = place_on(next, self.scale);
                    unsafe {
                        let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.left, r.top, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE);
                    }
                }
            }
            HK_QUIT => unsafe { PostQuitMessage(0) },
            _ => {}
        }
        self.dirty = true;
    }
}

unsafe fn read_pixel(g: &Gfx, srv: &windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView, x: u32, y: u32) -> windows_core::Result<[u8; 4]> {
    unsafe {
        let tex: ID3D11Texture2D = srv.GetResource()?.cast()?;
        let mut d = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut d);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: d.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut st = None;
        g.gpu.device.CreateTexture2D(&desc, None, Some(&mut st))?;
        let st = st.unwrap();
        let b = D3D11_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
        g.gpu.context.CopySubresourceRegion(&st, 0, 0, 0, 0, &tex, 0, Some(&b));
        let mut mapped = Default::default();
        g.gpu.context.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let p = std::slice::from_raw_parts(mapped.pData as *const u8, 4);
        let out = [p[0], p[1], p[2], p[3]];
        g.gpu.context.Unmap(&st, 0);
        Ok(out)
    }
}

/// Cor de um pixel da tela (RGB), lida pelo GDI.
unsafe fn screen_pixel(x: i32, y: i32) -> [u8; 3] {
    use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
    unsafe {
        let dc = GetDC(None);
        let c = GetPixel(dc, x, y).0;
        ReleaseDC(None, dc);
        [(c & 0xff) as u8, ((c >> 8) & 0xff) as u8, ((c >> 16) & 0xff) as u8]
    }
}

/// Há uma janela em tela cheia (jogo, vídeo, apresentação) no monitor `hmon`?
unsafe fn is_fullscreen_on(hmon: HMONITOR, ours: HWND) -> bool {
    unsafe {
        if let Ok(state) = SHQueryUserNotificationState() {
            if state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_PRESENTATION_MODE {
                return true;
            }
        }
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == ours {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls) as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        if matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return false;
        }
        if MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) != hmon {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let m = monitor_info(hmon).rcMonitor;
        r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
    }
}

unsafe extern "system" fn on_foreground(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if let Some(a) = app() {
        a.check_fullscreen();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
        if a.hwnd != hwnd {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match msg {
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                a.dirty = true;
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_MOUSEMOVE => {
                if let Some(off) = a.dragging {
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let _ = SetWindowPos(hwnd, None, p.x - off.x, p.y - off.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                    return LRESULT(0);
                }
                let x = (lp.0 & 0xffff) as i16 as f32;
                let y = ((lp.0 >> 16) & 0xffff) as i16 as f32;
                a.cursor = Some((x, y));
                if !a.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    a.tracking = TrackMouseEvent(&mut tme).is_ok();
                }
                let (w, h) = a.client_size();
                a.dock.set_cursor(a.cursor, w, h, a.scale);
                a.dirty = true;
                LRESULT(0)
            }
            WM_MOUSELEAVE_ => {
                a.tracking = false;
                a.cursor = None;
                let (w, h) = a.client_size();
                a.dock.set_cursor(None, w, h, a.scale);
                a.dirty = true;
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                if wp.0 & 0x0008 != 0 {
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    a.dragging = Some(POINT { x: p.x - a.win_rect.left, y: p.y - a.win_rect.top });
                    SetCapture(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if a.dragging.take().is_some() {
                    let _ = ReleaseCapture();
                }
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGED => {
                a.on_window_moved();
                LRESULT(0)
            }
            WM_DPICHANGED => {
                a.scale = (wp.0 & 0xffff) as f32 / 96.0;
                if let Some(g) = &mut a.gfx {
                    if let Ok(t) = a_text(&g.gpu, a.scale) {
                        g.text = t;
                    }
                }
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                log::info!("configuração de monitores mudou");
                a.on_window_moved();
                a.capture = None;
                a.update_capture();
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                if wp.0 as u32 == PBT_POWERSETTINGCHANGE {
                    let s = &*(lp.0 as *const POWERBROADCAST_SETTING);
                    if s.PowerSetting == GUID_POWER_SAVING_STATUS && s.DataLength >= 1 {
                        let on = s.Data[0] != 0;
                        if on != a.battery_saver {
                            log::info!("economia de bateria: {on}");
                            a.battery_saver = on;
                            a.update_capture();
                        }
                    }
                }
                LRESULT(1)
            }
            WM_HOTKEY => {
                a.on_hotkey(wp.0 as i32);
                LRESULT(0)
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_HUD => a.update_hud(),
                    TIMER_FULLSCREEN => a.check_fullscreen(),
                    TIMER_QUIT => PostQuitMessage(a.exit_code),
                    TIMER_SELFTEST => a.selftest(),
                    x if x == TIMER_SELFTEST + 100 => {
                        let _ = KillTimer(Some(hwnd), x);
                        a.selftest_loop_check();
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            m if m == WM_APP_CAPTURE => {
                if let Some(c) = &a.capture {
                    c.acknowledge();
                }
                a.bg_dirty = true;
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn a_text(gpu: &Gpu, scale: f32) -> windows_core::Result<IDWriteTextFormat> {
    unsafe {
        gpu.dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            DWRITE_FONT_WEIGHT_SEMI_BOLD,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            12.0 * scale,
            w!("pt-BR"),
        )
    }
}

#[allow(dead_code)]
fn _unused(_: PCWSTR) {}
