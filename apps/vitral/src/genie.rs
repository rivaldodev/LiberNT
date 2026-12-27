//! Efeito gênio: a janela escorre para dentro do ícone dela no dock, e volta dele.
//!
//! - Dá para inverter no meio: outro clique no ícone faz a janela voltar de onde estava.
//! - Uma thread curta tira uma foto da janela; a janela principal desenha essa foto em fatias
//!   finas que se afunilam até o ícone. Tudo (foto, janela e memória de vídeo) some no fim.
//! - O Windows não deixa fotografar uma janela já minimizada: para o caminho de volta fica
//!   guardada uma cópia pequena em JPG (só das últimas janelas), apagada quando a janela fecha.
//! - Qualquer falha cai no caminho comum: a janela minimiza (ou volta) sem o efeito.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_LINEAR, ID2D1Bitmap1};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::w;

use vitral_render::{Gpu, Surface};

use crate::apps;
use crate::dock::Edge;

/// A foto ficou pronta: wparam = janela, lparam = `Box<Shot>` (0 = não deu).
pub const WM_APP_GENIE: u32 = WM_APP + 160;

/// Duração de um sentido inteiro.
const DURATION: f32 = 0.40;
/// Foto demorou mais que isto (programa ocupado): segue sem o efeito.
const SHOT_LIMIT: Duration = Duration::from_millis(220);
/// Quanto a foto espera por cima até a janela de verdade reaparecer.
const HANDOVER: Duration = Duration::from_millis(450);
/// Espessura de cada fatia (pixels): fina o bastante para a curva não ter degraus.
const SLICE: f32 = 2.0;
/// Quantas fotos ficam guardadas para a volta (~100 a 300 KB cada).
const KEEP: usize = 8;

static ON: AtomicBool = AtomicBool::new(true);

pub fn set_enabled(on: bool) {
    ON.store(on, Ordering::Relaxed);
    if !on {
        clear();
        if let Ok(mut s) = SAVED.lock() {
            s.clear();
        }
    }
}

pub fn enabled() -> bool {
    ON.load(Ordering::Relaxed) && !crate::appearance::reduced_motion()
}

/// Foto da janela (BGRA de cima para baixo) e onde ela estava na tela.
pub struct Shot {
    w: u32,
    h: u32,
    rect: RECT,
    bgra: Vec<u8>,
}

struct Saved {
    hwnd: isize,
    rect: RECT,
    jpg: Vec<u8>,
}

static SAVED: Mutex<VecDeque<Saved>> = Mutex::new(VecDeque::new());

struct View {
    host: HWND,
    surface: Surface,
    bmp: ID2D1Bitmap1,
    size: (f32, f32),
    origin: (i32, i32),
    /// Cantos arredondados da janela (pixels).
    round: f32,
}

impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.host);
        }
    }
}

enum Stage {
    /// Esperando a foto, desde quando.
    Shooting(Instant),
    Running,
    /// Já no lugar: esperando a janela de verdade aparecer embaixo.
    Landing(Instant),
}

struct Flight {
    hwnd: HWND,
    icon: RECT,
    edge: Edge,
    /// Indo para o dock (senão, voltando).
    to_dock: bool,
    /// 0 = janela no lugar, 1 = dentro do ícone.
    t: f32,
    last: Instant,
    stage: Stage,
    was_iconic: bool,
    geo: Geo,
    view: Option<View>,
    prints: bool,
}

thread_local! {
    static FLIGHTS: RefCell<Vec<Flight>> = const { RefCell::new(Vec::new()) };
}

// ---------- formato (contas puras, testadas) ----------

/// Contas no sentido do dock: `d` cresce em direção ao dock, `a` corre ao longo dele.
#[derive(Clone, Copy, Debug, Default)]
struct Geo {
    d0: f32,
    d1: f32,
    a0: f32,
    a1: f32,
    /// Centro do ícone no sentido `d`, e as pontas dele em `a`.
    id: f32,
    ia0: f32,
    ia1: f32,
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

impl Geo {
    fn new(win: RECT, icon: RECT, edge: Edge) -> Geo {
        let (wl, wt, wr, wb) = (win.left as f32, win.top as f32, win.right as f32, win.bottom as f32);
        let (il, it, ir, ib) = (icon.left as f32, icon.top as f32, icon.right as f32, icon.bottom as f32);
        let (ix, iy) = ((il + ir) * 0.5, (it + ib) * 0.5);
        match edge {
            Edge::Bottom => Geo { d0: wt, d1: wb, a0: wl, a1: wr, id: iy, ia0: il, ia1: ir },
            Edge::Top => Geo { d0: -wb, d1: -wt, a0: wl, a1: wr, id: -iy, ia0: il, ia1: ir },
            Edge::Left => Geo { d0: -wr, d1: -wl, a0: wt, a1: wb, id: -ix, ia0: it, ia1: ib },
            Edge::Right => Geo { d0: wl, d1: wr, a0: wt, a1: wb, id: ix, ia0: it, ia1: ib },
        }
    }

    /// Começo e fim da janela no sentido do dock no instante `t`.
    fn span(&self, t: f32) -> (f32, f32) {
        // Primeiro a ponta perto do dock alcança o ícone; depois o resto escorre por dentro.
        let reach = smooth(t / 0.45);
        let slide = smooth((t - 0.22) / 0.78);
        let far = mix(self.d0, self.id, slide);
        (far, mix(self.d1, self.id, reach).max(far))
    }

    /// Bordas da janela (ao longo do dock) na altura `d`: o funil.
    fn sides(&self, t: f32, d: f32) -> (f32, f32) {
        let squeeze = smooth(t / 0.45);
        let len = self.id - self.d0;
        let u = if len.abs() < 1.0 { 1.0 } else { ((d - self.d0) / len).clamp(0.0, 1.0) };
        let k = smooth(u) * squeeze;
        // Janela já em cima do ícone (len ~ 0): encolhe por igual.
        let k = k.max(smooth((t - 0.6) / 0.4) * if len < 60.0 { 1.0 } else { 0.0 });
        (mix(self.a0, self.ia0, k), mix(self.a1, self.ia1, k))
    }
}

// ---------- uso pelo dock ----------

/// Existe um voo desta janela agora?
pub fn flying(h: HWND) -> bool {
    FLIGHTS.with_borrow(|f| f.iter().any(|x| x.hwnd == h))
}

/// Clique com a janela no meio do voo: inverte o sentido. Devolve se havia voo.
pub fn reverse(h: HWND) -> bool {
    FLIGHTS.with_borrow_mut(|f| {
        let Some(x) = f.iter_mut().find(|x| x.hwnd == h) else { return false };
        // Já pousando com a janela de volta: não há o que inverter.
        if matches!(x.stage, Stage::Running) {
            x.to_dock = !x.to_dock;
        }
        true
    })
}

/// Minimiza com o efeito. `false`: quem chamou minimiza do jeito comum.
pub fn minimize(owner: HWND, h: HWND, icon: RECT, edge: Edge, prints: bool) -> bool {
    if !enabled() || flying(h) || unsafe { IsIconic(h).as_bool() || IsHungAppWindow(h).as_bool() } {
        return false;
    }
    start(owner, h, icon, edge, prints, true, |h| shoot(h))
}

/// Restaura com o efeito (só com a foto guardada). `false`: restaura do jeito comum.
pub fn restore(owner: HWND, h: HWND, icon: RECT, edge: Edge, prints: bool) -> bool {
    if !enabled() || flying(h) || !unsafe { IsIconic(h).as_bool() } {
        return false;
    }
    if !SAVED.lock().is_ok_and(|s| s.iter().any(|x| x.hwnd == h.0 as isize)) {
        return false;
    }
    start(owner, h, icon, edge, prints, false, |h| {
        let (rect, jpg) = SAVED.lock().ok().and_then(|s| s.iter().find(|x| x.hwnd == h.0 as isize).map(|x| (x.rect, x.jpg.clone())))?;
        let (w, h, bgra) = vitral_convert::decode_image(&jpg).ok()?;
        Some(Shot { w, h, rect, bgra })
    })
}

fn start(owner: HWND, h: HWND, icon: RECT, edge: Edge, prints: bool, to_dock: bool, take: impl FnOnce(HWND) -> Option<Shot> + Send + 'static) -> bool {
    let (o, raw) = (owner.0 as isize, h.0 as isize);
    let spawned = std::thread::Builder::new()
        .name("efeito-genio".into())
        .stack_size(512 * 1024)
        .spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let p = take(HWND(raw as *mut _)).map_or(0, |s| Box::into_raw(Box::new(s)) as isize);
            unsafe {
                if PostMessageW(Some(HWND(o as *mut _)), WM_APP_GENIE, WPARAM(raw as usize), LPARAM(p)).is_err() && p != 0 {
                    drop(Box::from_raw(p as *mut Shot));
                }
                windows::Win32::System::Com::CoUninitialize();
            }
        })
        .is_ok();
    if spawned {
        let now = Instant::now();
        FLIGHTS.with_borrow_mut(|f| {
            f.push(Flight {
                hwnd: h,
                icon,
                edge,
                to_dock,
                t: if to_dock { 0.0 } else { 1.0 },
                last: now,
                stage: Stage::Shooting(now),
                was_iconic: !to_dock,
                geo: Geo::default(),
                view: None,
                prints,
            })
        });
    }
    spawned
}

/// Fotografa a janela inteira, sem a sombra e sem as bordas invisíveis de redimensionar.
fn shoot(h: HWND) -> Option<Shot> {
    unsafe {
        let (mut outer, mut seen) = (RECT::default(), RECT::default());
        GetWindowRect(h, &mut outer).ok()?;
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut seen as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            seen = outer;
        }
        let seen = RECT { left: seen.left.max(outer.left), top: seen.top.max(outer.top), right: seen.right.min(outer.right), bottom: seen.bottom.min(outer.bottom) };
        let (ow, oh) = (outer.right - outer.left, outer.bottom - outer.top);
        let (w, hh) = (seen.right - seen.left, seen.bottom - seen.top);
        if w < 80 || hh < 60 || ow > 16_000 || oh > 16_000 {
            return None;
        }
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ow,
                biHeight: -oh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let out = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok().and_then(|bmp| {
            let old = SelectObject(dc, bmp.into());
            // 2 = PW_RENDERFULLCONTENT: pega também o que é desenhado pela placa de vídeo.
            let ok = PrintWindow(h, dc, PRINT_WINDOW_FLAGS(2)).as_bool();
            let _ = GdiFlush();
            let shot = (ok && !bits.is_null()).then(|| {
                let all = std::slice::from_raw_parts(bits as *const u8, (ow * oh * 4) as usize);
                let (dx, dy) = ((seen.left - outer.left) as usize, (seen.top - outer.top) as usize);
                let row = w as usize * 4;
                let mut bgra = Vec::with_capacity(row * hh as usize);
                for y in 0..hh as usize {
                    let s = ((y + dy) * ow as usize + dx) * 4;
                    bgra.extend_from_slice(&all[s..s + row]);
                }
                Shot { w: w as u32, h: hh as u32, rect: seen, bgra }
            });
            SelectObject(dc, old);
            let _ = DeleteObject(bmp.into());
            shot
        });
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        out.filter(|s| !blank(&s.bgra))
    }
}

/// Foto toda preta: o programa não deixou fotografar (vídeo protegido, por exemplo).
fn blank(bgra: &[u8]) -> bool {
    let step = (bgra.len() / 4 / 400).max(1) * 4;
    bgra.chunks_exact(4).step_by(step / 4).all(|p| p[0] < 3 && p[1] < 3 && p[2] < 3)
}

/// Minimiza ou restaura sem a animação do Windows (que voaria por cima da nossa).
/// A opção do Windows volta ao que era logo em seguida e nunca é gravada.
fn quietly(h: HWND, minimize: bool) {
    static ONE: Mutex<()> = Mutex::new(());
    let raw = h.0 as isize;
    let _ = std::thread::Builder::new().name("genio-janela".into()).stack_size(64 * 1024).spawn(move || unsafe {
        let _one = ONE.lock();
        let h = HWND(raw as *mut _);
        let was = crate::minfx::native_animation();
        if was {
            crate::minfx::set_native_animation(false);
        }
        let _ = ShowWindowAsync(h, if minimize { SW_MINIMIZE } else { SW_RESTORE });
        let t0 = Instant::now();
        while IsIconic(h).as_bool() != minimize && t0.elapsed() < Duration::from_millis(250) {
            std::thread::sleep(Duration::from_millis(5));
        }
        if was {
            crate::minfx::set_native_animation(true);
        }
        if !minimize {
            apps::activate(h);
        }
    });
}

// ---------- uso pelo laço principal ----------

/// A foto chegou.
pub fn on_shot(gpu: Option<&Gpu>, wp: WPARAM, lp: LPARAM) {
    let shot = (lp.0 != 0).then(|| unsafe { *Box::from_raw(lp.0 as *mut Shot) });
    let h = HWND(wp.0 as *mut _);
    let Some(mut f) = FLIGHTS.with_borrow_mut(|f| {
        let i = f.iter().position(|x| x.hwnd == h && matches!(x.stage, Stage::Shooting(_)))?;
        Some(f.remove(i))
    }) else {
        return;
    };
    let ready = match (gpu, shot) {
        (Some(gpu), Some(shot)) => match open(gpu, &f, &shot) {
            Ok(v) => Some((v, shot)),
            Err(e) => {
                log::warn!("efeito gênio: {e}");
                None
            }
        },
        _ => {
            log::debug!("efeito gênio: sem foto desta janela; seguindo sem o efeito");
            None
        }
    };
    let Some((view, shot)) = ready else {
        plain(&f);
        return;
    };
    f.geo = Geo::new(shot.rect, f.icon, f.edge);
    f.view = Some(view);
    f.last = Instant::now();
    f.stage = Stage::Running;
    if let Err(e) = gpu.map_or(Ok(()), |g| draw(g, &f)) {
        log::warn!("efeito gênio: {e}");
        plain(&f);
        return;
    }
    unsafe {
        if let Some(v) = &f.view {
            let _ = ShowWindow(v.host, SW_SHOWNOACTIVATE);
        }
    }
    if f.to_dock {
        // A foto já está por cima: a janela de verdade pode sair.
        apps::cancel_activation();
        quietly(h, true);
        keep(h, shot);
    }
    FLIGHTS.with_borrow_mut(|l| l.push(f));
}

/// Sem o efeito: faz só o que foi pedido.
fn plain(f: &Flight) {
    if f.to_dock { apps::minimize(f.hwnd) } else { apps::activate(f.hwnd) }
}

/// Guarda a foto (em JPG) para a volta.
fn keep(h: HWND, shot: Shot) {
    let raw = h.0 as isize;
    let _ = std::thread::Builder::new().name("genio-foto".into()).stack_size(256 * 1024).spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let jpg = vitral_convert::encode_jpg(shot.w, shot.h, shot.bgra, 0.82);
        if let (Ok(jpg), Ok(mut s)) = (jpg, SAVED.lock()) {
            s.retain(|x| x.hwnd != raw && unsafe { IsWindow(Some(HWND(x.hwnd as *mut _))).as_bool() });
            while s.len() >= KEEP {
                s.pop_front();
            }
            s.push_back(Saved { hwnd: raw, rect: shot.rect, jpg });
        }
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    });
}

/// Esquece as fotos de janelas que já fecharam.
pub fn prune() {
    if let Ok(mut s) = SAVED.lock() {
        if !s.is_empty() {
            s.retain(|x| unsafe { IsWindow(Some(HWND(x.hwnd as *mut _))).as_bool() });
        }
    }
}

fn open(gpu: &Gpu, f: &Flight, shot: &Shot) -> windows_core::Result<View> {
    static CLASS: Once = Once::new();
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        CLASS.call_once(|| {
            let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: w!("VitralNTGenio"), ..Default::default() };
            RegisterClassExW(&wc);
        });
        let (r, i) = (shot.rect, f.icon);
        let all = RECT { left: r.left.min(i.left) - 2, top: r.top.min(i.top) - 2, right: r.right.max(i.right) + 2, bottom: r.bottom.max(i.bottom) + 2 };
        let (w, h) = (all.right - all.left, all.bottom - all.top);
        // Camada + transparente: o mouse atravessa (o dock continua recebendo os cliques).
        let host = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            w!("VitralNTGenio"),
            w!(""),
            WS_POPUP,
            all.left,
            all.top,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        )?;
        let made = (|| -> windows_core::Result<_> {
            let _ = SetLayeredWindowAttributes(host, COLORREF(0), 255, LWA_ALPHA);
            if !f.prints {
                let _ = SetWindowDisplayAffinity(host, WDA_EXCLUDEFROMCAPTURE);
            }
            let surface = Surface::new(gpu, host, w as u32, h as u32)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let bmp = gpu.d2d.CreateBitmap(D2D_SIZE_U { width: shot.w, height: shot.h }, Some(shot.bgra.as_ptr() as *const _), shot.w * 4, &props)?;
            Ok((surface, bmp))
        })();
        match made {
            Ok((surface, bmp)) => {
                let mon = MonitorFromRect(&shot.rect, MONITOR_DEFAULTTONEAREST);
                // No Windows 11 as janelas têm cantos redondos (menos as maximizadas).
                let full = IsZoomed(f.hwnd).as_bool() || crate::sys::monitor_info(mon).rcWork == shot.rect;
                let round = if vitral_core::winver::get().is_win11() && !full { 8.0 * crate::sys::monitor_scale(mon) } else { 0.0 };
                Ok(View { host, surface, bmp, size: (shot.w as f32, shot.h as f32), origin: (all.left, all.top), round })
            }
            Err(e) => {
                let _ = DestroyWindow(host);
                Err(e)
            }
        }
    }
}

/// Algum voo precisa de quadro (ou de atenção)?
pub fn busy() -> bool {
    FLIGHTS.with_borrow(|f| {
        f.iter().any(|x| match x.stage {
            // A foto que não chegou a tempo também precisa de um quadro, para desistir do efeito.
            Stage::Shooting(t) => t.elapsed() >= SHOT_LIMIT,
            _ => true,
        })
    })
}

/// Quando olhar de novo para uma foto que não chega.
pub fn wake() -> Option<Instant> {
    FLIGHTS.with_borrow(|f| f.iter().filter_map(|x| if let Stage::Shooting(t) = x.stage { Some(t + SHOT_LIMIT) } else { None }).min())
}

/// Anda e desenha todos os voos.
pub fn frame(gpu: &Gpu) -> windows_core::Result<()> {
    let now = Instant::now();
    let mut list = FLIGHTS.with_borrow_mut(std::mem::take);
    let mut result = Ok(());
    list.retain_mut(|f| {
        let alive = unsafe { IsWindow(Some(f.hwnd)).as_bool() };
        if !alive {
            return false;
        }
        let iconic = unsafe { IsIconic(f.hwnd).as_bool() };
        f.was_iconic |= iconic;
        match f.stage {
            Stage::Shooting(t) => {
                if now.duration_since(t) >= SHOT_LIMIT {
                    log::info!("efeito gênio: o programa demorou a responder; seguindo sem o efeito");
                    plain(f);
                    return false;
                }
                true
            }
            Stage::Landing(t) => {
                // Dois quadros depois de a janela voltar, a foto pode sair sem piscar.
                if iconic && now.duration_since(t) < HANDOVER {
                    return true;
                }
                if !iconic && now.duration_since(t) < Duration::from_millis(60) {
                    return true;
                }
                false
            }
            Stage::Running => {
                // A janela voltou por outro caminho (Alt+Tab, por exemplo): a foto sai da frente.
                if f.was_iconic && !iconic {
                    return false;
                }
                let dt = now.duration_since(f.last).as_secs_f32().min(1.0 / 30.0) * vitral_ui::spring::speed();
                f.last = now;
                let step = dt / DURATION;
                f.t = (f.t + if f.to_dock { step } else { -step }).clamp(0.0, 1.0);
                // O programa não deixou minimizar (roda como administrador, por exemplo): volta.
                if f.to_dock && f.t > 0.7 && !f.was_iconic {
                    f.to_dock = false;
                }
                if let Err(e) = draw(gpu, f) {
                    result = Err(e);
                    if !f.to_dock {
                        apps::activate(f.hwnd);
                    }
                    return false;
                }
                if f.to_dock && f.t >= 1.0 {
                    return false;
                }
                if !f.to_dock && f.t <= 0.0 {
                    quietly(f.hwnd, false);
                    f.stage = Stage::Landing(now);
                }
                true
            }
        }
    });
    // Voos que nasceram enquanto desenhava (nenhum, na prática) continuam na lista.
    FLIGHTS.with_borrow_mut(|l| l.extend(list));
    result
}

fn draw(gpu: &Gpu, f: &Flight) -> windows_core::Result<()> {
    let Some(v) = &f.view else { return Ok(()) };
    let (g, d2d) = (&f.geo, &gpu.d2d);
    let (d0, d1) = g.span(f.t);
    let (ox, oy) = (v.origin.0 as f32, v.origin.1 as f32);
    let (sw, sh) = v.size;
    // No fim do voo a foto se dissolve no ícone.
    let alpha = 1.0 - 0.75 * ((f.t - 0.88) / 0.12).clamp(0.0, 1.0);
    let len = (d1 - d0).max(0.5);
    let depth = if matches!(f.edge, Edge::Bottom | Edge::Top) { sh } else { sw };
    let across = if matches!(f.edge, Edge::Bottom | Edge::Top) { sw } else { sh };
    unsafe {
        d2d.SetTarget(v.surface.d2d_target());
        d2d.BeginDraw();
        d2d.Clear(Some(&D2D1_COLOR_F::default()));
        let mut d = d0.floor();
        while d < d1 {
            let e = (d + SLICE).min(d1.ceil());
            // Que pedaço da janela aparece nesta fatia (0 = ponta de longe, 1 = ponta do dock).
            let (v0, v1) = (((d - d0) / len).clamp(0.0, 1.0), ((e - d0) / len).clamp(0.0, 1.0));
            let (a0, a1) = g.sides(f.t, (d + e) * 0.5);
            // Cantos redondos da janela, enquanto ela ainda parece uma janela.
            let edge_px = (v0.min(1.0 - v1)).max(0.0) * depth;
            let cut = if v.round > 0.0 && edge_px < v.round { v.round - (v.round * v.round - (v.round - edge_px).powi(2)).max(0.0).sqrt() } else { 0.0 };
            let k = (a1 - a0) / across;
            let (a0, a1) = (a0 + cut * k, a1 - cut * k);
            let (dst, src) = match f.edge {
                Edge::Bottom => (
                    D2D_RECT_F { left: a0 - ox, top: d - oy, right: a1 - ox, bottom: e - oy },
                    D2D_RECT_F { left: cut, top: v0 * sh, right: sw - cut, bottom: v1 * sh },
                ),
                Edge::Top => (
                    D2D_RECT_F { left: a0 - ox, top: -e - oy, right: a1 - ox, bottom: -d - oy },
                    D2D_RECT_F { left: cut, top: (1.0 - v1) * sh, right: sw - cut, bottom: (1.0 - v0) * sh },
                ),
                Edge::Right => (
                    D2D_RECT_F { left: d - ox, top: a0 - oy, right: e - ox, bottom: a1 - oy },
                    D2D_RECT_F { left: v0 * sw, top: cut, right: v1 * sw, bottom: sh - cut },
                ),
                Edge::Left => (
                    D2D_RECT_F { left: -e - ox, top: a0 - oy, right: -d - ox, bottom: a1 - oy },
                    D2D_RECT_F { left: (1.0 - v1) * sw, top: cut, right: (1.0 - v0) * sw, bottom: sh - cut },
                ),
            };
            if src.right > src.left && src.bottom > src.top {
                d2d.DrawBitmap(&v.bmp, Some(&dst), alpha, D2D1_INTERPOLATION_MODE_LINEAR, Some(&src), None);
            }
            d = e;
        }
        let end = d2d.EndDraw(None, None);
        d2d.SetTarget(None);
        end?;
    }
    v.surface.present()
}

/// Fecha tudo (placa de vídeo trocada, saindo do Vitral). Nenhuma janela fica perdida:
/// quem estava voltando volta do jeito comum.
pub fn clear() {
    for f in FLIGHTS.with_borrow_mut(std::mem::take) {
        if matches!(f.stage, Stage::Shooting(_)) || !f.to_dock {
            plain(&f);
        }
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: RECT = RECT { left: 400, top: 100, right: 1400, bottom: 800 };

    #[test]
    fn comeca_na_janela_e_termina_no_icone() {
        let icon = RECT { left: 900, top: 1020, right: 950, bottom: 1070 };
        let g = Geo::new(WIN, icon, Edge::Bottom);
        assert_eq!(g.span(0.0), (100.0, 800.0));
        assert_eq!(g.sides(0.0, 500.0), (400.0, 1400.0));
        let (a, b) = g.span(1.0);
        assert!((a - 1045.0).abs() < 0.01 && (b - 1045.0).abs() < 0.01);
        assert_eq!(g.sides(1.0, 1045.0), (900.0, 950.0));
    }

    #[test]
    fn afunila_sem_se_cruzar_em_qualquer_borda() {
        for (edge, icon) in [
            (Edge::Bottom, RECT { left: 100, top: 1020, right: 150, bottom: 1070 }),
            (Edge::Top, RECT { left: 1700, top: 5, right: 1750, bottom: 55 }),
            (Edge::Left, RECT { left: 5, top: 500, right: 55, bottom: 550 }),
            (Edge::Right, RECT { left: 1860, top: 200, right: 1910, bottom: 250 }),
        ] {
            let g = Geo::new(WIN, icon, edge);
            let mut before = f32::MIN;
            for i in 0..=100 {
                let t = i as f32 / 100.0;
                let (d0, d1) = g.span(t);
                assert!(d0 <= d1 + 0.01, "{edge:?} t={t}");
                assert!(d0 >= before - 0.01, "a ponta de longe nunca volta: {edge:?} t={t}");
                before = d0;
                for k in 0..=10 {
                    let (a, b) = g.sides(t, d0 + (d1 - d0) * k as f32 / 10.0);
                    assert!(a <= b, "{edge:?} t={t}: {a} > {b}");
                }
            }
        }
    }

    #[test]
    fn foto_preta_e_descartada() {
        assert!(blank(&vec![0u8; 4000 * 4]));
        let mut v = vec![0u8; 4000 * 4];
        v.iter_mut().for_each(|b| *b = 90);
        assert!(!blank(&v));
    }
}
