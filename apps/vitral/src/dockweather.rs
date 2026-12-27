//! Neve ou chuva em cima do dock (desligado de fábrica).
//!
//! A neve se acumula na borda do vidro e o mouse a varre; a chuva respinga. Fica numa janela
//! própria que o mouse atravessa, só sobre o dock. Desenha a ~30 quadros por segundo e só com o
//! dock à mostra: escondido, em tela cheia, na bateria economizando ou com o movimento reduzido,
//! a janela some e o gasto é zero.

use std::cell::RefCell;
use std::sync::Once;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED};
use windows::Win32::Graphics::Direct2D::{D2D1_ELLIPSE, ID2D1SolidColorBrush};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::w;
use windows_numerics::Vector2;

use vitral_render::{Gpu, Surface};

/// Onde fica guardado: `neve`, `chuva`, `clima` ou nada.
pub const KEY: &str = "dock_clima";

const FRAME: Duration = Duration::from_millis(33);
/// Altura do céu em cima do dock (DIP).
const SKY: f32 = 92.0;
/// Quanto a janela passa dos lados do dock (DIP).
const MARGIN: f32 = 14.0;
/// Largura de cada coluna de neve (DIP) e altura máxima do monte.
const COL: f32 = 4.0;
const MAX_PILE: f32 = 6.5;
/// Quanto o mouse varre para cada lado (DIP).
const BROOM: f32 = 13.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    Snow,
    Rain,
    /// Neva ou chove quando está nevando ou chovendo na sua cidade.
    Follow,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::Off, Mode::Snow, Mode::Rain, Mode::Follow];

    pub fn key(self) -> &'static str {
        match self {
            Mode::Off => "",
            Mode::Snow => "neve",
            Mode::Rain => "chuva",
            Mode::Follow => "clima",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::Off => "Desligado",
            Mode::Snow => "Neve",
            Mode::Rain => "Chuva",
            Mode::Follow => "Seguir o clima da cidade",
        }
    }

    pub fn from_key(k: Option<&str>) -> Mode {
        Mode::ALL.into_iter().find(|m| Some(m.key()) == k).unwrap_or(Mode::Off)
    }

    /// O que cai agora. `code`: tempo atual da cidade (código WMO), se conhecido.
    pub fn now(self, code: Option<u32>) -> Option<Fall> {
        match (self, code) {
            (Mode::Off, _) => None,
            (Mode::Snow, _) => Some(Fall::Snow),
            (Mode::Rain, _) => Some(Fall::Rain),
            (Mode::Follow, Some(71..=77 | 85 | 86)) => Some(Fall::Snow),
            (Mode::Follow, Some(51..=67 | 80..=82 | 95..=99)) => Some(Fall::Rain),
            (Mode::Follow, _) => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fall {
    Snow,
    Rain,
}

#[derive(Clone, Copy)]
struct Flake {
    x: f32,
    y: f32,
    vy: f32,
    size: f32,
    phase: f32,
}

/// Neve varrida ou respingo de chuva.
#[derive(Clone, Copy)]
struct Bit {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    life: f32,
    size: f32,
}

/// Simulação em DIP, sem nada do Windows (testada).
struct Sim {
    w: f32,
    /// Linha do vidro do dock.
    ground: f32,
    fall: Fall,
    drops: Vec<Flake>,
    pile: Vec<f32>,
    bits: Vec<Bit>,
    seed: u32,
    time: f32,
}

impl Sim {
    fn new(w: f32, ground: f32, fall: Fall) -> Sim {
        let n = match fall {
            Fall::Snow => (w / 10.0) as usize,
            Fall::Rain => (w / 17.0) as usize,
        };
        let mut s = Sim { w, ground, fall, drops: Vec::new(), pile: vec![0.0; (w / COL).ceil().max(1.0) as usize], bits: Vec::new(), seed: 0x9E37_79B9, time: 0.0 };
        for _ in 0..n.clamp(14, 100) {
            let y = s.rnd() * ground;
            let d = s.spawn(y);
            s.drops.push(d);
        }
        s
    }

    fn rnd(&mut self) -> f32 {
        // xorshift: basta para enfeite.
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1u32 << 24) as f32
    }

    fn spawn(&mut self, y: f32) -> Flake {
        let (x, k, phase) = (self.rnd() * self.w, self.rnd(), self.rnd() * std::f32::consts::TAU);
        match self.fall {
            // Poucos flocos grandes (perto) e muitos pequenos (longe): dá profundidade.
            Fall::Snow => Flake { x, y, vy: 14.0 + 20.0 * k, size: 0.9 + 1.7 * k * k, phase },
            Fall::Rain => Flake { x, y, vy: 230.0 + 110.0 * k, size: 7.0 + 6.0 * k, phase },
        }
    }

    /// Colunas onde o dock está mesmo embaixo (as margens não acumulam neve).
    fn on_dock(&self, x: f32) -> bool {
        // Os cantos do dock são redondos: a neve começa um pouco para dentro.
        x > MARGIN + 17.0 && x < self.w - MARGIN - 17.0
    }

    fn step(&mut self, dt: f32, broom: Option<(f32, f32)>) {
        self.time += dt;
        let mut drops = std::mem::take(&mut self.drops);
        for d in &mut drops {
            d.y += d.vy * dt;
            if self.fall == Fall::Snow {
                d.x += (self.time * 0.9 + d.phase).sin() * 7.0 * dt;
            }
            let c = ((d.x / COL) as usize).min(self.pile.len() - 1);
            let floor = self.ground - self.pile[c];
            if d.y < floor {
                continue;
            }
            if self.on_dock(d.x) {
                match self.fall {
                    Fall::Snow => {
                        // O floco se espalha pelas colunas vizinhas: monte macio desde o começo.
                        for (i, k) in [(c.wrapping_sub(1), 0.25), (c, 0.5), (c + 1, 0.25)] {
                            if let Some(h) = self.pile.get_mut(i) {
                                *h = (*h + d.size * 0.55 * k).min(MAX_PILE);
                            }
                        }
                    }
                    Fall::Rain => {
                        for _ in 0..2 {
                            let (a, b) = (self.rnd() - 0.5, self.rnd());
                            self.bits.push(Bit { x: d.x, y: self.ground - 1.0, vx: a * 60.0, vy: -28.0 - 34.0 * b, life: 0.26, size: 0.9 });
                        }
                    }
                }
            } else if d.y < self.ground + 4.0 {
                continue;
            }
            *d = self.spawn(-4.0);
        }
        self.drops = drops;
        if self.fall == Fall::Snow {
            self.settle();
            if let Some((x, dir)) = broom {
                self.sweep(x, dir);
            }
        }
        for b in &mut self.bits {
            b.vy += 190.0 * dt;
            b.x += b.vx * dt;
            b.y += b.vy * dt;
            b.life -= dt;
        }
        let limit = self.ground + 3.0;
        self.bits.retain(|b| b.life > 0.0 && b.y < limit);
        self.bits.truncate(160);
    }

    /// Montes altos escorregam para o lado: a neve fica ondulada, sem espetos.
    fn settle(&mut self) {
        for i in 1..self.pile.len() {
            let d = self.pile[i] - self.pile[i - 1];
            if d.abs() > 0.7 {
                let m = (d.abs() - 0.7) * 0.25 * d.signum();
                self.pile[i] -= m;
                self.pile[i - 1] += m;
            }
        }
        let n = self.pile.len();
        for i in 0..n {
            if !self.on_dock((i as f32 + 0.5) * COL) {
                self.pile[i] = 0.0;
            }
        }
    }

    /// O mouse passou: a neve da faixa voa para o lado em que ele ia.
    fn sweep(&mut self, x: f32, dir: f32) {
        for i in 0..self.pile.len() {
            let cx = (i as f32 + 0.5) * COL;
            if (cx - x).abs() > BROOM || self.pile[i] < 0.25 {
                continue;
            }
            let h = std::mem::take(&mut self.pile[i]);
            for _ in 0..(h * 0.8).ceil() as usize {
                let (a, b, c) = (self.rnd(), self.rnd(), self.rnd());
                self.bits.push(Bit { x: cx, y: self.ground - h * a, vx: dir * (30.0 + 70.0 * b) + (a - 0.5) * 24.0, vy: -24.0 - 46.0 * c, life: 0.55 + 0.35 * a, size: 0.8 + 0.8 * b });
            }
        }
    }
}

/// Um dock onde o efeito deve aparecer: corpo na tela e escala.
#[derive(Clone, Copy, PartialEq)]
pub struct Spot {
    pub body: RECT,
    pub scale: f32,
}

struct Sky {
    spot: Spot,
    host: HWND,
    surface: Surface,
    brush: ID2D1SolidColorBrush,
    rect: RECT,
    sim: Sim,
    mouse: Option<POINT>,
}

impl Drop for Sky {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.host);
        }
    }
}

struct State {
    skies: Vec<Sky>,
    last: Instant,
}

thread_local! {
    static S: RefCell<Option<State>> = const { RefCell::new(None) };
}

pub fn close() {
    S.take();
}

pub fn is_open() -> bool {
    S.with_borrow(|s| s.is_some())
}

/// Quando desenhar de novo.
pub fn next() -> Instant {
    S.with_borrow(|s| s.as_ref().map_or_else(Instant::now, |s| s.last + FRAME))
}

/// Um quadro: abre, muda de lugar ou fecha as janelas conforme os docks à mostra.
pub fn frame(gpu: &Gpu, spots: &[Spot], fall: Fall, prints: bool) -> windows_core::Result<()> {
    S.with_borrow_mut(|slot| {
        let now = Instant::now();
        let st = slot.get_or_insert_with(|| State { skies: Vec::new(), last: now - FRAME });
        let dt = now.duration_since(st.last).as_secs_f32().min(0.1);
        st.last = now;
        st.skies.retain(|s| s.sim.fall == fall && spots.contains(&s.spot));
        for spot in spots {
            if !st.skies.iter().any(|s| s.spot == *spot) {
                st.skies.push(open(gpu, *spot, fall, prints)?);
            }
        }
        let mut p = POINT::default();
        let cursor = unsafe { GetCursorPos(&mut p) }.is_ok().then_some(p);
        for s in &mut st.skies {
            let k = s.spot.scale;
            let broom = cursor.and_then(|p| {
                let before = s.mouse.replace(p)?;
                let (x, y) = ((p.x - s.rect.left) as f32 / k, (p.y - s.rect.top) as f32 / k);
                let near = (y - s.sim.ground).abs() < 12.0 && x > 0.0 && x < s.sim.w;
                (near && p.x != before.x).then(|| (x, (p.x - before.x).signum() as f32))
            });
            s.sim.step(dt, broom);
            draw(gpu, s)?;
        }
        Ok(())
    })
}

fn open(gpu: &Gpu, spot: Spot, fall: Fall, prints: bool) -> windows_core::Result<Sky> {
    static CLASS: Once = Once::new();
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        CLASS.call_once(|| {
            let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: w!("VitralNTNeve"), ..Default::default() };
            RegisterClassExW(&wc);
        });
        let k = spot.scale;
        let (m, sky) = ((MARGIN * k) as i32, (SKY * k) as i32);
        let rect = RECT { left: spot.body.left - m, top: spot.body.top - sky, right: spot.body.right + m, bottom: spot.body.top + (4.0 * k) as i32 };
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let host = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            w!("VitralNTNeve"),
            w!(""),
            WS_POPUP,
            rect.left,
            rect.top,
            w,
            h,
            None,
            None,
            Some(hinst),
            None,
        )?;
        let made = (|| -> windows_core::Result<_> {
            let _ = SetLayeredWindowAttributes(host, COLORREF(0), 255, LWA_ALPHA);
            if !prints {
                let _ = SetWindowDisplayAffinity(host, WDA_EXCLUDEFROMCAPTURE);
            }
            let surface = Surface::new(gpu, host, w as u32, h as u32)?;
            let brush = gpu.d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
            Ok((surface, brush))
        })();
        match made {
            Ok((surface, brush)) => {
                let _ = ShowWindow(host, SW_SHOWNOACTIVATE);
                let sim = Sim::new(w as f32 / k, sky as f32 / k, fall);
                Ok(Sky { spot, host, surface, brush, rect, sim, mouse: None })
            }
            Err(e) => {
                let _ = DestroyWindow(host);
                Err(e)
            }
        }
    }
}

fn draw(gpu: &Gpu, s: &Sky) -> windows_core::Result<()> {
    let (d2d, k, sim) = (&gpu.d2d, s.spot.scale, &s.sim);
    let dot = |x: f32, y: f32, r: f32| D2D1_ELLIPSE { point: Vector2 { x: x * k, y: y * k }, radiusX: r * k, radiusY: r * k };
    let color = |a: f32| D2D1_COLOR_F { r: 0.96, g: 0.98, b: 1.0, a };
    unsafe {
        // O monte de neve é uma forma só, com a linha de cima suavizada.
        let pile = if sim.pile.iter().any(|h| *h > 0.05) {
            let g = gpu.d2d_factory.CreatePathGeometry()?;
            let sink = g.Open()?;
            let at = |i: usize| sim.pile[i.min(sim.pile.len() - 1)];
            sink.BeginFigure(Vector2 { x: 0.0, y: (sim.ground + 0.6) * k }, D2D1_FIGURE_BEGIN_FILLED);
            for i in 0..sim.pile.len() {
                let h = (at(i.saturating_sub(1)) + at(i) * 2.0 + at(i + 1)) * 0.25;
                sink.AddLine(Vector2 { x: (i as f32 + 0.5) * COL * k, y: (sim.ground + 0.6 - h) * k });
            }
            sink.AddLine(Vector2 { x: sim.w * k, y: (sim.ground + 0.6) * k });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            Some(g)
        } else {
            None
        };
        d2d.SetTarget(s.surface.d2d_target());
        d2d.BeginDraw();
        d2d.Clear(Some(&D2D1_COLOR_F::default()));
        for d in &sim.drops {
            // Aparece aos poucos no alto do céu, sem linha de corte.
            let fade = (d.y / 26.0).clamp(0.0, 1.0);
            match sim.fall {
                Fall::Snow => {
                    s.brush.SetColor(&color((0.45 + 0.2 * d.size).min(0.95) * fade));
                    d2d.FillEllipse(&dot(d.x, d.y, d.size), &s.brush);
                }
                Fall::Rain => {
                    s.brush.SetColor(&D2D1_COLOR_F { r: 0.78, g: 0.88, b: 1.0, a: 0.42 * fade });
                    d2d.DrawLine(Vector2 { x: d.x * k, y: (d.y - d.size) * k }, Vector2 { x: d.x * k, y: d.y * k }, &s.brush, 1.1 * k, None);
                }
            }
        }
        for b in &sim.bits {
            s.brush.SetColor(&color((b.life * 3.0).clamp(0.0, 0.9)));
            d2d.FillEllipse(&dot(b.x, b.y, b.size), &s.brush);
        }
        if let Some(g) = &pile {
            s.brush.SetColor(&color(0.96));
            d2d.FillGeometry(g, &s.brush, None);
        }
        let end = d2d.EndDraw(None, None);
        d2d.SetTarget(None);
        end?;
    }
    s.surface.present()
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(s: &mut Sim, secs: f32) {
        for _ in 0..(secs * 30.0) as usize {
            s.step(1.0 / 30.0, None);
        }
    }

    #[test]
    fn neve_acumula_tem_limite_e_some_na_varrida() {
        let mut s = Sim::new(800.0, SKY, Fall::Snow);
        run(&mut s, 120.0);
        assert!(s.pile.iter().sum::<f32>() > 20.0, "não acumulou");
        assert!(s.pile.iter().all(|h| (0.0..=MAX_PILE + 0.01).contains(h)));
        // As pontas (cantos redondos do dock) ficam limpas.
        assert_eq!(s.pile[0], 0.0);
        assert_eq!(*s.pile.last().unwrap(), 0.0);
        let i = (400.0 / COL) as usize;
        s.pile[i] = 3.0;
        s.step(1.0 / 30.0, Some((400.0, 1.0)));
        assert!(s.pile[i] < 0.25);
        assert!(!s.bits.is_empty() && s.bits.len() <= 160);
        run(&mut s, 2.0);
        assert!(s.bits.is_empty(), "a neve varrida some");
    }

    #[test]
    fn chuva_nao_acumula_e_a_quantidade_e_fixa() {
        let mut s = Sim::new(600.0, SKY, Fall::Rain);
        let n = s.drops.len();
        run(&mut s, 30.0);
        assert_eq!(s.drops.len(), n);
        assert!(s.pile.iter().all(|h| *h == 0.0));
        assert!(s.bits.len() <= 160);
        assert!(s.drops.iter().all(|d| d.y < SKY + 20.0));
    }

    #[test]
    fn segue_o_clima_da_cidade() {
        assert_eq!(Mode::Follow.now(Some(73)), Some(Fall::Snow));
        assert_eq!(Mode::Follow.now(Some(63)), Some(Fall::Rain));
        assert_eq!(Mode::Follow.now(Some(1)), None);
        assert_eq!(Mode::Follow.now(None), None);
        assert_eq!(Mode::Snow.now(None), Some(Fall::Snow));
        for m in Mode::ALL {
            assert_eq!(Mode::from_key(Some(m.key())), m);
        }
    }
}
