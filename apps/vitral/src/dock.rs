//! Dock: barra de apps de vidro na parte de baixo da tela.
//!
//! - Apps fixados (começa com os que estão fixados na barra do Windows) e apps abertos.
//! - Ampliação em onda ao passar o mouse, nome do app em cima do ícone.
//! - Clique: abre o app; se já está aberto, traz para a frente (ou minimiza/alterna janelas).
//! - Arrastar para reordenar; arrastar para cima e soltar tira do dock.
//! - Botão direito: janelas do app, nova janela, fixar/desafixar, fechar, opções do dock.
//! - Ocultar automaticamente: nunca, quando uma janela encostar, ou sempre.
//!
//! Só redesenha quando algo muda ou anima; parado, não gasta CPU.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{D2D1_ELLIPSE, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_ROUNDED_RECT, ID2D1Bitmap1, ID2D1SolidColorBrush};
use windows_numerics::Vector2;
use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, HMONITOR, RGN_OR, SetWindowRgn};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_NEW, ABM_REMOVE, ABM_SETPOS, ABM_QUERYPOS, APPBARDATA};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use vitral_core::settings::Settings;
use vitral_glass::capture::Capture;
use vitral_glass::{GlassParams, GlassRenderer, Quality, ShapeRect};
use vitral_render::{Gpu, Surface};
use vitral_ui::spring::Spring;

use crate::apps::{self, AppRef, Win};
use crate::draw::{self, rect};
use crate::preview::{self, Preview};
use crate::sys;
use crate::text::{self, Fonts};

pub const CLASS_NAME: PCWSTR = w!("VitralNTDock");

/// Altura da janela do dock (DIP): corpo + ícone ampliado + nome em cima.
const WIN_H: f32 = 170.0;
/// Margem dos lados da janela para a ampliação e os nomes não cortarem (DIP).
const SIDE: f32 = 130.0;
const GAP: f32 = 10.0;
const PAD: f32 = 10.0;
const BOTTOM: f32 = 6.0;
const SEP_W: f32 = 14.0;
/// Ampliação máxima e alcance (em ícones) da onda.
const MAG: f32 = 1.6;
const RANGE: f32 = 2.8;
/// Ampliação "no lugar": só o ícone sob o mouse cresce e nenhum vizinho anda.
const MAG_PLACE: f32 = 1.42;
/// Quanto o mouse precisa andar com o botão apertado para virar arrastar (DIP).
const DRAG_START: f32 = 6.0;
/// Arrastar acima disto (DIP acima do corpo) e soltar = tirar do dock.
const REMOVE_ABOVE: f32 = 70.0;

/// Folga antes de esconder quando o mouse sai (modo ocultar).
const HIDE_GRACE: Duration = Duration::from_millis(600);
/// Quanto tempo o mouse precisa ficar encostado na borda para o dock escondido aparecer.
/// Evita o dock subir toda vez que o mouse passa perto da borda.
const EDGE_DWELL: Duration = Duration::from_millis(170);
/// Em outro monitor a espera é maior: encostar lá embaixo de passagem não chama o dock.
const VISIT_DWELL: Duration = Duration::from_millis(350);
/// Mouse deslizando pela borda (pixels): passou disso, a espera recomeça (não é um pedido).
const EDGE_TRAVEL: i32 = 40;
/// Visita a outro monitor com o mouse largado na borda: depois disso o dock volta para casa.
const VISIT_IDLE: Duration = Duration::from_secs(8);
/// Novas tentativas de carregar um ícone que falhou (logo depois de ligar o PC o Windows
/// ainda não responde por alguns apps).
const ICON_RETRY: [u64; 4] = [2, 6, 20, 60];
/// O ícone balança quando o app não abre.
const SHAKE: Duration = Duration::from_millis(480);
/// Mini dock (tela cheia): ícones pequenininhos no topo da tela.
const MINI_ICON: f32 = 22.0;
const MINI_WIN_H: f32 = 96.0;
const MINI_TOP: f32 = 4.0;

pub const WM_APP_DOCK_APPBAR: u32 = WM_APP + 40;

/// Borda da tela onde o dock fica.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Bottom,
    Top,
    Left,
    Right,
}

impl Edge {
    pub const ALL: [Edge; 4] = [Edge::Bottom, Edge::Left, Edge::Right, Edge::Top];
    pub fn key(self) -> &'static str {
        match self {
            Edge::Bottom => "baixo",
            Edge::Top => "cima",
            Edge::Left => "esquerda",
            Edge::Right => "direita",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Edge::Bottom => "Embaixo",
            Edge::Top => "Em cima",
            Edge::Left => "À esquerda",
            Edge::Right => "À direita",
        }
    }
    pub fn from_key(s: Option<&str>) -> Self {
        Edge::ALL.into_iter().find(|e| Some(e.key()) == s).unwrap_or(Edge::Bottom)
    }
    fn side(self) -> bool {
        matches!(self, Edge::Left | Edge::Right)
    }
}

/// O mouse está encostado (no último pixel) na borda `edge` do monitor?
fn on_edge(monitor: RECT, cursor: POINT, edge: Edge) -> bool {
    let along_x = cursor.x >= monitor.left && cursor.x < monitor.right;
    let along_y = cursor.y >= monitor.top && cursor.y < monitor.bottom;
    match edge {
        Edge::Bottom => along_x && cursor.y == monitor.bottom - 1,
        Edge::Top => along_x && cursor.y == monitor.top,
        Edge::Left => along_y && cursor.x == monitor.left,
        Edge::Right => along_y && cursor.x == monitor.right - 1,
    }
}

/// Monitores que têm o próprio dock extra (o principal não visita nem responde por eles).
static EXTRA_MONITORS: std::sync::Mutex<Vec<isize>> = std::sync::Mutex::new(Vec::new());

pub fn set_extra_monitors(list: &[HMONITOR]) {
    if let Ok(mut m) = EXTRA_MONITORS.lock() {
        *m = list.iter().map(|h| h.0 as isize).collect();
    }
}

fn has_extra(mon: HMONITOR) -> bool {
    EXTRA_MONITORS.lock().is_ok_and(|m| m.contains(&(mon.0 as isize)))
}

/// Opção de um dock: o do monitor `slot` (1, 2, …) tem a dele; sem ela, vale a de todos.
/// `slot` 0 é o dock principal, que usa sempre a de todos.
pub fn slot_pref<'a>(settings: &'a Settings, slot: usize, key: &str) -> Option<&'a str> {
    if slot > 0 {
        if let Some(v) = settings.get(&slot_key(slot, key)).filter(|v| !v.is_empty()) {
            return Some(v);
        }
    }
    settings.get(key)
}

fn slot_key(slot: usize, key: &str) -> String {
    if slot > 0 { format!("{key}@m{slot}") } else { key.to_string() }
}

fn slot_bool(settings: &Settings, slot: usize, key: &str, default: bool) -> bool {
    if slot > 0 && settings.get(&slot_key(slot, key)).is_some_and(|v| !v.is_empty()) {
        return settings.get_bool(&slot_key(slot, key), default);
    }
    settings.get_bool(key, default)
}

/// Opções que cada monitor pode ter do seu jeito.
pub const SLOT_KEYS: [&str; 6] = ["dock_tamanho", "dock_ocultar", "dock_borda", "dock_estilo", "dock_ampliacao", "dock_ampliacao_estilo"];

/// Volta todos os docks extras a seguir o principal (e religa os desligados num monitor só).
pub fn reset_slots(settings: &mut Settings) {
    for slot in 1..=8 {
        for key in SLOT_KEYS.iter().copied().chain(["dock_desligado"]) {
            let k = slot_key(slot, key);
            if settings.get(&k).is_some_and(|v| !v.is_empty()) {
                settings.set(&k, "");
            }
        }
    }
}

/// O dock deste monitor foi desligado só nele?
pub fn slot_off(settings: &Settings, slot: usize) -> bool {
    settings.get(&slot_key(slot, "dock_desligado")) == Some("sim")
}

pub fn set_slot_off(settings: &mut Settings, slot: usize) {
    settings.set(&slot_key(slot, "dock_desligado"), "sim");
}

/// Dois pontos da tela a no máximo `d` pixels um do outro?
fn near(a: POINT, b: POINT, d: i32) -> bool {
    (a.x - b.x).abs() <= d && (a.y - b.y).abs() <= d
}

fn cursor_pos() -> Option<POINT> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok()? };
    Some(p)
}

/// Quanto o ícone sai do lugar ao balançar (-1 a 1), `t` segundos depois da falha.
fn shake_offset(t: f32) -> f32 {
    let k = t / SHAKE.as_secs_f32();
    if !(0.0..1.0).contains(&k) { 0.0 } else { (k * std::f32::consts::TAU * 3.0).sin() * (1.0 - k) }
}

/// Espaço extra (DIPs) ao lado do dock vertical, para o nome do app sob o mouse.
const SIDE_LABEL: f32 = 190.0;

/// Converte do sentido do dock (u ao longo da borda, v crescendo em direção à borda)
/// para a janela. Embaixo é igual; nas outras bordas gira ou espelha (os ícones e textos
/// continuam em pé: só as posições mudam).
#[derive(Clone, Copy)]
struct Mapper {
    edge: Edge,
    /// Espessura da janela (DIPs).
    th: f32,
    s: f32,
}

impl Mapper {
    fn to_phys(&self, u: f32, v: f32) -> (f32, f32) {
        match self.edge {
            Edge::Bottom => (u, v),
            Edge::Top => (u, self.th - v),
            Edge::Left => (self.th - v, u),
            Edge::Right => (v, u),
        }
    }
    fn to_logical(&self, x: f32, y: f32) -> (f32, f32) {
        match self.edge {
            Edge::Bottom => (x, y),
            Edge::Top => (x, self.th - y),
            Edge::Left => (y, self.th - x),
            Edge::Right => (y, x),
        }
    }
    /// Retângulo (DIPs) no sentido do dock → na janela: (x, y, w, h).
    fn rect(&self, u: f32, v: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
        let (x0, y0) = self.to_phys(u, v);
        let (x1, y1) = self.to_phys(u + w, v + h);
        (x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs())
    }
    /// Igual a `rect`, já em pixels, pronto para o Direct2D.
    fn px(&self, u: f32, v: f32, w: f32, h: f32) -> D2D_RECT_F {
        let (x, y, w, h) = self.rect(u, v, w, h);
        rect(x * self.s, y * self.s, w * self.s, h * self.s)
    }
    /// Ponto (DIPs no sentido do dock) → pixels da janela.
    fn pt_px(&self, u: f32, v: f32) -> (f32, f32) {
        let (x, y) = self.to_phys(u, v);
        (x * self.s, y * self.s)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoHide {
    Never,
    Smart,
    Always,
}

impl AutoHide {
    pub fn key(self) -> &'static str {
        match self {
            AutoHide::Never => "nunca",
            AutoHide::Smart => "inteligente",
            AutoHide::Always => "sempre",
        }
    }
    fn from_key(s: Option<&str>) -> Self {
        match s {
            Some("nunca") => AutoHide::Never,
            Some("sempre") => AutoHide::Always,
            _ => AutoHide::Smart,
        }
    }
}

/// Tamanhos dos ícones (nome, DIP, valor salvo).
pub const ICON_SIZES: [(&str, f32, &str); 3] = [("Pequenos", 38.0, "pequeno"), ("Médios", 44.0, "medio"), ("Grandes", 54.0, "grande")];

/// Botão "Todos os apps" (logo do Windows) no meio do dock. Fica salvo junto com os fixados,
/// para guardar o lugar se a pessoa arrastar.
pub const ALL_APPS: &str = "vitral:todos-os-apps";

fn is_all_apps(it: &Item) -> bool {
    it.app.launch == ALL_APPS
}

/// Separador que o usuário põe entre os apps (guardado junto com os fixados).
pub const SEPARATOR: &str = "vitral:separador";

fn is_sep(it: &Item) -> bool {
    it.app.launch == SEPARATOR
}

fn sep_item(icon: f32) -> Item {
    let app = AppRef { launch: SEPARATOR.into(), name: String::new(), exe: None, aumid: None };
    let mut it = Item::new(app, true, icon, false);
    it.appear.target = 1.0;
    it.icon_tried = true;
    it
}

fn all_apps_item(icon: f32) -> Item {
    let app = AppRef { launch: ALL_APPS.into(), name: "Todos os apps".into(), exe: None, aumid: None };
    let mut it = Item::new(app, true, icon, false);
    it.appear.target = 1.0;
    it.icon_tried = true;
    it
}

/// Duração de cada pulinho do ícone enquanto o app abre.
/// Tempo para a etiqueta com o nome do app aparecer.
const LABEL_FADE: Duration = Duration::from_millis(140);
const BOUNCE_HOP: f32 = 0.42;
/// Duração da onda que sai do ícone ao abrir.
const RIPPLE: Duration = Duration::from_millis(700);

struct Item {
    app: AppRef,
    pinned: bool,
    /// Janelas do app, da mais recente para a mais antiga.
    windows: Vec<HWND>,
    icon: Option<ID2D1Bitmap1>,
    icon_tried: bool,
    /// O ícone falhou: quantas vezes, e quando tentar de novo.
    icon_fails: u8,
    icon_retry: Option<Instant>,
    /// O app não abriu: o ícone balança a partir deste instante.
    shake: Option<Instant>,
    /// Grupo de apps: ícones pequenos dos primeiros apps, desenhados como uma pasta.
    minis: Vec<ID2D1Bitmap1>,
    /// Grupo de apps ainda sem nenhum app dentro.
    empty_group: bool,
    size: Spring,
    appear: Spring,
    /// Pulinho ao abrir (até a primeira janela aparecer).
    bounce_until: Option<Instant>,
    /// Aberto pelo dock e ainda sem janela: quando, e qual janela estava na frente.
    launched: Option<(Instant, isize)>,
    bounce_start: Instant,
    /// Pedindo atenção (janela piscando na barra).
    attention: bool,
    /// Não lidas (do título da janela); 0 = sem número.
    badge: u32,
    /// Escala do ícone ao apertar/soltar (mola com um pouco de balanço).
    press: Spring,
    /// Onda que sai do ícone ao abrir o app.
    ripple: Option<Instant>,
}

impl Item {
    fn new(app: AppRef, pinned: bool, icon: f32, visible: bool) -> Self {
        let mut appear = Spring::new(if visible { 1.0 } else { 0.0 }, 0.28, 0.9);
        appear.target = 1.0;
        Self {
            app,
            pinned,
            windows: Vec::new(),
            icon: None,
            icon_tried: false,
            icon_fails: 0,
            icon_retry: None,
            shake: None,
            minis: Vec::new(),
            empty_group: false,
            size: Spring::new(icon, 0.16, 0.92).with_epsilon(0.05),
            appear,
            bounce_until: None,
            launched: None,
            bounce_start: Instant::now(),
            attention: false,
            badge: 0,
            press: Spring::new(1.0, 0.26, 0.5).with_epsilon(0.002),
            ripple: None,
        }
    }
    fn removing(&self) -> bool {
        self.appear.target == 0.0
    }
}

struct Gfx {
    surface: Surface,
    glass: GlassRenderer,
    brush: ID2D1SolidColorBrush,
    fonts: Fonts,
}

/// O que o dock pega emprestado da ilha para desenhar.
pub struct Env<'a> {
    pub gpu: &'a Gpu,
    pub capture: Option<&'a Capture>,
    pub live: bool,
    pub quality: Quality,
}

/// O que o menu do dock pediu para a ilha fazer.
pub enum Request {
    None,
    /// Ligar/desligar o esconder da barra do Windows.
    ToggleTaskbar,
    /// O app do Google fixo foi ligado ou desligado.
    Google,
    /// Desligar o dock.
    TurnOff,
    /// Desligar só o dock extra deste monitor.
    TurnOffHere(usize),
    /// Liga ou desliga um dock em cada monitor.
    ToggleAll,
    /// Abrir a visão geral das janelas.
    Overview,
    /// Abrir (ou fechar) a grade com todos os apps.
    AllApps,
}

pub struct Dock {
    pub hwnd: HWND,
    /// 0 = dock principal; 1, 2, … = dock extra, preso ao monitor com esse número.
    pub slot: usize,
    /// Ampliação "no lugar" (senão, em onda).
    in_place: bool,
    /// Fundo do Windows atrás do vidro (vidro leve, ou dock extra sem captura do monitor dele).
    light: crate::lightglass::Slot,
    pub hmon: HMONITOR,
    gfx: Option<Gfx>,
    params: GlassParams,
    items: Vec<Item>,
    cache: HashMap<isize, Win>,
    own_pid: u32,
    pub scale: f32,
    icon: f32,
    magnify: bool,
    pub autohide: AutoHide,
    /// 0 = aparecendo, 1 = escondido.
    hide: Spring,
    pub win_rect: RECT,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    left_at: Option<Instant>,
    pressed: Option<(usize, f32, f32)>,
    dragging: Option<usize>,
    pub taskbar_hidden: bool,
    /// Minimizar e restaurar voando para o ícone do dock (animação do próprio Windows).
    pub minimize_to_icon: bool,
    fullscreen: bool,
    overlap: bool,
    appbar: bool,
    pub dirty: bool,
    /// Rodinha sobre um app: (app, próxima janela da vez) para alternar entre as janelas dele.
    wheel_cycle: Option<(usize, usize)>,
    /// Desde quando o mouse está sobre este app (a etiqueta com o nome aparece suave).
    label_since: Option<(usize, Instant)>,
    /// Alt+1 a Alt+9 ligados (o nome do app mostra o atalho dele).
    pub alt_keys: bool,
    /// Alt segurado: cada app mostra o número do atalho dele.
    numbers: bool,
    pub bg_dirty: bool,
    last_bg: Instant,
    last_frame: Instant,
    windows_dirty: Option<Instant>,
    region: Option<(i32, i32, i32, i32, i32, i32, i32)>,
    shell_msg: u32,
    foreground: HWND,
    /// A swapchain precisa mudar de tamanho (janela mudou).
    need_resize: bool,
    need_fonts: bool,
    /// Menu do dock aberto (o dock não se coloca por cima dele).
    menu_open: bool,
    /// Miniaturas das janelas do app sob o mouse.
    preview: Option<Preview>,
    /// Ícone sob o mouse e desde quando (para abrir as miniaturas).
    hover_item: Option<(usize, Instant)>,
    /// Ícone clicado: não abre miniaturas nele até o mouse ir para outro.
    suppress_item: Option<usize>,
    /// Desde quando o mouse está fora do dock e das miniaturas.
    preview_away: Option<Instant>,
    prints: bool,
    pub frames: u64,
    /// Monitor "de casa" do dock (o configurado). `hmon` é onde ele está agora.
    home: HMONITOR,
    hinst: HINSTANCE,
    /// Tela cheia no monitor de casa: vira o mini dock no topo.
    mini: bool,
    /// Mini dock sempre à mostra (senão aparece ao encostar no topo).
    mini_always: bool,
    /// Jogo em tela cheia exclusiva: dock escondido de vez.
    game: bool,
    /// O dock está visitando outro monitor (apareceu porque o mouse encostou embaixo dele).
    visiting: bool,
    /// Apareceu pela borda: a faixa inteira de baixo mantém o dock aberto.
    edge_reveal: bool,
    /// Mouse encostado na borda desde quando, e em qual monitor.
    edge_since: Option<(Instant, HMONITOR)>,
    /// Onde o mouse estava quando encostou na borda.
    edge_from: POINT,
    /// Mouse largado neste ponto quando a visita acabou: não chama o dock até ele se mexer.
    parked: Option<POINT>,
    /// Última posição do mouse conferida e desde quando ele está parado nela.
    rest: Option<(POINT, Instant)>,
    /// Próxima conferida de "o mouse saiu mesmo?" (sem o aviso de saída do Windows).
    check_at: Option<Instant>,
    /// Quadros seguidos sem descanso (para o log dizer o que não para): início e quantidade.
    run: Option<(Instant, u32)>,
    run_logged: bool,
    /// Os monitores mudaram: o app chama `apply_display` quando eles sossegarem.
    display_pending: bool,
    /// Demonstração: o mouse é de mentira.
    demo_mouse: bool,
    /// Um arquivo está sendo arrastado sobre o dock (ou a borda) agora.
    drag_over: bool,
    /// Faixas de 1 pixel na borda de baixo de cada monitor (aparecem nos que não têm o dock).
    edges: Vec<(HWND, HMONITOR)>,
    /// Dentro do SetWindowPos de `place` (o WM_DPICHANGED que chega no meio é tratado depois).
    placing: bool,
    /// Borda da tela onde o dock fica.
    pub edge: Edge,
    /// Estilo barra: o corpo ocupa a borda inteira (como a barra de tarefas).
    full_bar: bool,
    /// Espaço reservado na tela pelo dock (pixels), para descontar da área útil.
    reserved: i32,
    /// Ícones trocados pela pessoa: app → arquivo.
    custom_icons: HashMap<String, String>,
    /// Pacote de ícones escolhido (pasta em `pacotes-de-icones`).
    icon_pack: Option<String>,
    /// Ícones tingidos na cor de destaque (e a cor usada, para recarregar quando ela muda).
    tinted: bool,
    tint_rgb: (f32, f32, f32),
    /// Pulso com a música: o app que toca (id do Windows) e o nível do som agora (0..1).
    pulse: Option<(String, f32)>,
}

/// O id do player (AUMID ou nome do executável) é deste app do dock?
fn plays_from(app: &AppRef, id: &str) -> bool {
    let id = id.to_lowercase();
    if id.is_empty() {
        return false;
    }
    // App da loja: o mesmo AUMID, ou o mesmo pacote (o que vem antes do "_").
    if let Some(a) = app.aumid.as_deref().map(str::to_lowercase) {
        let pkg = |s: &str| s.split(['_', '!']).next().unwrap_or("").to_string();
        if a == id || (!pkg(&a).is_empty() && pkg(&a) == pkg(&id)) {
            return true;
        }
    }
    // Programa comum: o nome do executável (com ou sem ".exe", ou no fim de um caminho).
    let Some(exe) = app.exe.as_deref().and_then(|e| std::path::Path::new(e).file_name()).map(|n| n.to_string_lossy().to_lowercase()) else { return false };
    let last = id.rsplit(['\\', '/']).next().unwrap_or(&id);
    last.trim_end_matches(".exe") == exe.trim_end_matches(".exe")
}

fn parse_custom_icons(s: Option<&str>) -> HashMap<String, String> {
    s.unwrap_or_default()
        .split('|')
        .filter_map(|p| p.split_once('>'))
        .filter(|(a, b)| !a.is_empty() && !b.is_empty())
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// Chave do app para o ícone trocado (o que abre, ou o programa).
fn icon_key(app: &AppRef) -> String {
    if !app.launch.is_empty() { app.launch.clone() } else { app.exe.clone().unwrap_or_else(|| app.name.clone()) }
}

const PREVIEW_DELAY: Duration = Duration::from_millis(550);
const PREVIEW_CLOSE: Duration = Duration::from_millis(350);

fn ease_wave(d: f32) -> f32 {
    if d.abs() >= RANGE { 0.0 } else { ((std::f32::consts::PI * d / RANGE).cos() + 1.0) * 0.5 }
}

/// Ampliação no lugar: cheia em cima do ícone e zero já no centro do vizinho.
fn place_wave(d: f32) -> f32 {
    let x = (1.0 - (d.abs() - 0.35).max(0.0) / 0.45).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

impl Dock {
    /// Nível do som do app que toca (o ícone dele pulsa de leve). `None`: ninguém pulsa.
    /// A cor da música mudou: redesenha o vidro.
    pub fn music_tint_changed(&mut self) {
        self.dirty = true;
    }

    pub fn set_pulse(&mut self, p: Option<(&str, f32)>) {
        // Sobe rápido com a batida e desce devagar (sem tremer).
        let p = p.map(|(id, peak)| {
            let old = self.pulse.as_ref().filter(|(a, _)| a == id).map_or(0.0, |x| x.1);
            let rate = if peak > old { 0.6 } else { 0.2 };
            (id, old + (peak - old) * rate)
        });
        let changed = match (&self.pulse, p) {
            (None, None) => false,
            (Some((a, x)), Some((b, y))) => a != b || (x - y).abs() > 0.01,
            _ => true,
        };
        if changed {
            self.pulse = p.map(|(id, l)| (id.to_string(), l));
            self.dirty = true;
        }
    }

    pub fn apply_preferences(&mut self, settings: &Settings) {
        let tinted = settings.get_bool("dock_icones_tingidos", false);
        let rgb = crate::appearance::accent();
        if tinted != self.tinted || (tinted && rgb != self.tint_rgb) {
            self.tinted = tinted;
            self.tint_rgb = rgb;
            self.reload_icons();
        }
        let slot = self.slot;
        self.magnify = slot_bool(settings, slot, "dock_ampliacao", true);
        self.in_place = slot_pref(settings, slot, "dock_ampliacao_estilo") == Some("lugar");
        self.mini_always = settings.get_bool("dock_mini_sempre", false);
        let autohide = AutoHide::from_key(slot_pref(settings, slot, "dock_ocultar"));
        let edge = Edge::from_key(slot_pref(settings, slot, "dock_borda"));
        let full_bar = slot_pref(settings, slot, "dock_estilo") == Some("barra");
        if edge != self.edge || full_bar != self.full_bar {
            self.set_edge(edge, full_bar);
        }
        let size = slot_pref(settings, slot, "dock_tamanho");
        let icon = ICON_SIZES.iter().find(|item| Some(item.2) == size).map_or(44.0, |item| item.1);
        if icon != self.icon {
            self.icon = icon;
            let size = self.ic();
            for item in &mut self.items {
                item.size.snap(size);
                item.icon = None;
                item.icon_tried = false;
            }
            self.region = None;
            self.update_appbar();
        }
        if autohide != self.autohide {
            self.autohide = autohide;
            self.overlap = false;
            self.check_overlap();
            self.update_appbar();
        }
        self.dirty = true;
    }

    /// `slot` 0: o dock principal. Outro número: dock extra preso ao monitor `hmon`.
    pub fn create(hinst: HINSTANCE, hmon: HMONITOR, slot: usize, settings: &Settings, prints: bool, taskbar_hidden: bool) -> windows_core::Result<Self> {
        // Monitor escolhido para o dock (1, 2, …); sem escolha, o mesmo da ilha.
        let hmon = if slot > 0 {
            hmon
        } else {
            settings
                .get("dock_monitor")
                .and_then(|v| v.parse::<usize>().ok())
                .and_then(|i| sys::monitors().get(i.wrapping_sub(1)).copied())
                .unwrap_or(hmon)
        };
        unsafe {
            let m = sys::monitor_info(hmon).rcMonitor;
            let hwnd = CreateWindowExW(
                WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!("VitralNT Dock"),
                WS_POPUP,
                m.left,
                m.bottom - WIN_H as i32,
                m.right - m.left,
                WIN_H as i32,
                None,
                None,
                Some(hinst),
                None,
            )?;
            if !prints {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            // Arquivos, atalhos e pastas arrastados do Explorador ou da área de trabalho.
            crate::shelf::accept_drops(hwnd);
            // E o aviso do Windows durante o arrastar (para aparecer mesmo escondido).
            crate::droptarget::register(hwnd, hwnd);
            let shell_msg = RegisterWindowMessageW(w!("SHELLHOOK"));
            let _ = RegisterShellHookWindow(hwnd);
            let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
            let size = slot_pref(settings, slot, "dock_tamanho");
            let icon = ICON_SIZES.iter().find(|s| Some(s.2) == size).map(|s| s.1).unwrap_or(44.0);
            let mut params = GlassParams::default();
            params.corner_radius = 20.0;
            params.shadow_opacity = 0.0;
            params.tint = [0.06, 0.07, 0.09, 0.34];
            params.body_alpha = 0.85;
            params.refraction = 14.0;
            params.edge_width = 12.0;
            params.cursor_radius = 80.0;
            params.cursor_intensity = 0.06;
            let mut d = Self {
                hwnd,
                slot,
                in_place: slot_pref(settings, slot, "dock_ampliacao_estilo") == Some("lugar"),
                light: Default::default(),
                hmon,
                gfx: None,
                params,
                items: Vec::new(),
                cache: HashMap::new(),
                own_pid: std::process::id(),
                scale,
                icon,
                magnify: slot_bool(settings, slot, "dock_ampliacao", true),
                autohide: AutoHide::from_key(slot_pref(settings, slot, "dock_ocultar")),
                hide: Spring::new(0.0, 0.22, 1.0),
                win_rect: RECT::default(),
                mouse: None,
                tracking: false,
                left_at: None,
                pressed: None,
                dragging: None,
                taskbar_hidden,
                minimize_to_icon: settings.get_bool("minimizar_no_dock", true),
                fullscreen: false,
                overlap: false,
                appbar: false,
                dirty: true,
                wheel_cycle: None,
                label_since: None,
                alt_keys: false,
                numbers: false,
                bg_dirty: true,
                last_bg: Instant::now() - Duration::from_secs(1),
                last_frame: Instant::now(),
                windows_dirty: None,
                region: None,
                shell_msg,
                foreground: GetForegroundWindow(),
                need_resize: false,
                need_fonts: false,
                menu_open: false,
                preview: None,
                hover_item: None,
                suppress_item: None,
                preview_away: None,
                prints,
                frames: 0,
                home: hmon,
                hinst,
                mini: false,
                mini_always: settings.get_bool("dock_mini_sempre", false),
                game: false,
                visiting: false,
                edge_reveal: false,
                edge_since: None,
                edge_from: POINT::default(),
                parked: None,
                rest: None,
                check_at: None,
                run: None,
                run_logged: false,
                display_pending: false,
                demo_mouse: false,
                drag_over: false,
                edges: Vec::new(),
                placing: false,
                edge: Edge::from_key(slot_pref(settings, slot, "dock_borda")),
                full_bar: slot_pref(settings, slot, "dock_estilo") == Some("barra"),
                reserved: 0,
                custom_icons: parse_custom_icons(settings.get("dock_icones")),
                icon_pack: settings.get("dock_pacote_icones").filter(|s| !s.is_empty()).map(String::from),
                tinted: settings.get_bool("dock_icones_tingidos", false),
                tint_rgb: crate::appearance::accent(),
                pulse: None,
            };
            // Fixados: os salvos; na primeira vez, os da barra do Windows.
            let pins: Vec<String> = match settings.get("dock_fixados") {
                Some(s) => s.split('|').filter(|p| !p.is_empty()).map(String::from).collect(),
                None => apps::taskbar_pins(),
            };
            for p in &pins {
                if p == ALL_APPS {
                    if !d.items.iter().any(is_all_apps) {
                        d.items.push(all_apps_item(icon));
                    }
                    continue;
                }
                if p == SEPARATOR {
                    d.items.push(sep_item(icon));
                    continue;
                }
                let a = AppRef::from_launch(p);
                log::debug!("dock: fixado {:?} exe={:?} id={:?} ({p})", a.name, a.exe, a.aumid);
                d.items.push(Item::new(a, true, icon, true));
            }
            // Primeira vez: o botão de todos os apps vai no meio dos fixados.
            if !d.items.iter().any(is_all_apps) {
                let at = d.items.len() / 2;
                d.items.insert(at, all_apps_item(icon));
            }
            d.refresh_windows();
            for it in &mut d.items {
                it.appear.snap(1.0);
            }
            d.place();
            d.refresh_edges();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let place = if slot > 0 { format!(" no monitor {slot}") } else { String::new() };
            log::info!("dock pronto{place}: {} apps ({} fixados)", d.items.len(), d.items.iter().filter(|i| i.pinned).count());
            Ok(d)
        }
    }

    pub fn init_graphics(&mut self, gpu: &Gpu) -> windows_core::Result<()> {
        self.gfx = None;
        self.light = Default::default();
        drop(self.preview.take());
        let (w, h) = self.win_px();
        let surface = Surface::new(gpu, self.hwnd, w as u32, h as u32)?;
        let glass = GlassRenderer::new(gpu)?;
        let brush = unsafe { gpu.d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)? };
        let fonts = Fonts::new(&gpu.dwrite, self.scale)?;
        self.gfx = Some(Gfx { surface, glass, brush, fonts });
        for it in &mut self.items {
            it.icon = None;
            it.icon_tried = false;
            it.minis.clear();
        }
        self.dirty = true;
        self.bg_dirty = true;
        Ok(())
    }

    pub fn waitable(&self) -> Option<HANDLE> {
        self.gfx.as_ref().map(|g| g.surface.waitable())
    }

    fn win_px(&self) -> (i32, i32) {
        (self.win_rect.right - self.win_rect.left, self.win_rect.bottom - self.win_rect.top)
    }

    /// Tamanho da janela em DIPs, no sentido do dock: (ao longo da borda, espessura).
    fn win_dip(&self) -> (f32, f32) {
        let (w, h) = self.win_px();
        let (w, h) = (w as f32 / self.scale, h as f32 / self.scale);
        if self.map_edge().side() { (h, w) } else { (w, h) }
    }

    /// Borda usada para as contas (o mini dock do modo tela cheia é sempre o de cima,
    /// que já é calculado direto na tela).
    fn map_edge(&self) -> Edge {
        if self.mini_now() { Edge::Bottom } else { self.edge }
    }

    /// Borda física onde o dock encosta agora.
    fn phys_edge(&self) -> Edge {
        if self.mini_now() { Edge::Top } else { self.edge }
    }

    fn mapper(&self) -> Mapper {
        Mapper { edge: self.map_edge(), th: self.win_dip().1, s: self.scale }
    }

    fn to_logical(&self, x: f32, y: f32) -> (f32, f32) {
        self.mapper().to_logical(x, y)
    }

    fn phys_rect(&self, u: f32, v: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
        self.mapper().rect(u, v, w, h)
    }

    /// Troca a borda (ou o estilo) com o dock aberto.
    pub fn set_edge(&mut self, edge: Edge, full_bar: bool) {
        log::info!("dock: borda {}, estilo {}", edge.key(), if full_bar { "barra" } else { "dock" });
        self.edge = edge;
        self.full_bar = full_bar;
        drop(self.preview.take());
        self.mouse = None;
        self.hover_item = None;
        if self.appbar {
            let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
            crate::tray::appbar_msg(ABM_REMOVE, &mut abd);
            self.appbar = false;
            self.reserved = 0;
        }
        self.win_rect = RECT::default();
        self.place();
        self.refresh_edges();
        self.update_appbar();
        self.place();
        self.dirty = true;
    }

    /// Os monitores mudaram e já sossegaram: refaz as bordas e o lugar do dock, uma vez.
    pub fn apply_display(&mut self) {
        self.display_pending = false;
        self.parked = None;
        self.edge_since = None;
        self.refresh_edges();
        self.place();
        self.dirty = true;
    }

    /// Muda o monitor "de casa" do dock.
    pub fn set_home(&mut self, mon: HMONITOR) {
        if mon == self.home && !self.visiting {
            return;
        }
        if self.appbar {
            let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
            crate::tray::appbar_msg(ABM_REMOVE, &mut abd);
            self.appbar = false;
            self.reserved = 0;
        }
        self.home = mon;
        self.move_to(mon);
        self.refresh_edges();
        self.update_appbar();
        self.place();
        self.dirty = true;
    }

    /// Onde a janela fica: embaixo do monitor (ou em cima da barra do Windows, se ela estiver lá).
    pub fn place(&mut self) {
        for _ in 0..2 {
            let info = sys::monitor_info(self.hmon);
            let m = info.rcMonitor;
            let work = info.rcWork;
            let own = if self.appbar { self.reserved } else { 0 };
            let r = if self.mini_now() {
                let h = (MINI_WIN_H * self.scale).round() as i32;
                RECT { left: m.left, top: m.top, right: m.right, bottom: m.top + h }
            } else {
                let h = (WIN_H * self.scale).round() as i32;
                let side = ((WIN_H + SIDE_LABEL) * self.scale).round() as i32;
                match self.edge {
                    Edge::Bottom => {
                        let bottom = if self.taskbar_hidden { m.bottom } else { (work.bottom + own).min(m.bottom) };
                        RECT { left: m.left, top: bottom - h, right: m.right, bottom }
                    }
                    // Em cima: logo abaixo da barra superior (que já reserva o topo).
                    Edge::Top => {
                        let top = (work.top - own).max(m.top);
                        RECT { left: m.left, top, right: m.right, bottom: top + h }
                    }
                    Edge::Left => {
                        let left = if self.taskbar_hidden { m.left } else { (work.left - own).max(m.left) };
                        RECT { left, top: work.top, right: left + side, bottom: work.bottom }
                    }
                    Edge::Right => {
                        let right = if self.taskbar_hidden { m.right } else { (work.right + own).min(m.right) };
                        RECT { left: right - side, top: work.top, right, bottom: work.bottom }
                    }
                }
            };
            if r == self.win_rect {
                break;
            }
            self.win_rect = r;
            self.placing = true;
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
            }
            self.placing = false;
            self.need_resize = true;
            self.region = None;
            self.bg_dirty = true;
            self.dirty = true;
            // Outro monitor com outra escala: refaz a conta com a escala nova.
            let sc = unsafe { GetDpiForWindow(self.hwnd) } as f32 / 96.0;
            if (sc - self.scale).abs() < 0.01 {
                break;
            }
            self.scale = sc;
            self.need_fonts = true;
            for it in &mut self.items {
                it.icon_tried = false;
            }
            self.win_rect = RECT::default();
        }
        self.update_appbar();
    }

    /// Tamanho atual dos ícones (pequenininho no mini dock).
    fn ic(&self) -> f32 {
        if self.mini_now() { MINI_ICON } else { self.icon }
    }

    /// Está como mini dock agora (tela cheia no monitor de casa)?
    fn mini_now(&self) -> bool {
        self.mini && !self.visiting
    }

    /// Espaço entre a base dos ícones e a base do corpo.
    fn icon_pad(&self) -> f32 {
        if self.mini_now() { 5.0 } else { 8.0 }
    }

    // ---------- bordas dos outros monitores ----------

    /// Recria as faixinhas de 1 pixel na borda de baixo de cada monitor.
    pub fn refresh_edges(&mut self) {
        unsafe {
            for (h, _) in self.edges.drain(..) {
                crate::droptarget::revoke(h);
                let _ = DestroyWindow(h);
            }
            // Dock extra: preso ao monitor dele, não precisa das faixinhas nos outros.
            if self.slot > 0 {
                return;
            }
            let mons = sys::monitors();
            if !mons.contains(&self.home) {
                // O monitor de casa saiu: o dock vai para o principal.
                self.home = sys::primary_monitor();
                self.hmon = self.home;
                self.visiting = false;
            } else if !mons.contains(&self.hmon) {
                self.hmon = self.home;
                self.visiting = false;
            }
            // Monitor com dock próprio não chama o principal.
            for mon in mons.into_iter().filter(|m| !has_extra(*m)) {
                let m = sys::monitor_info(mon).rcMonitor;
                let (ex, ey, ew, eh) = match self.edge {
                    Edge::Bottom => (m.left, m.bottom - 1, m.right - m.left, 1),
                    Edge::Top => (m.left, m.top, m.right - m.left, 1),
                    Edge::Left => (m.left, m.top, 1, m.bottom - m.top),
                    Edge::Right => (m.right - 1, m.top, 1, m.bottom - m.top),
                };
                let Ok(h) = CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                    CLASS_NAME,
                    w!("VitralNT Dock (borda)"),
                    WS_POPUP,
                    ex,
                    ey,
                    ew,
                    eh,
                    None,
                    None,
                    Some(self.hinst),
                    None,
                ) else {
                    continue;
                };
                // Quase invisível, mas recebe o mouse.
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA);
                if !self.prints {
                    let _ = SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE);
                }
                crate::droptarget::register(h, self.hwnd);
                self.edges.push((h, mon));
            }
        }
        self.show_edges();
    }

    /// Só aparecem as bordas dos monitores onde o dock não está.
    fn show_edges(&self) {
        for (h, mon) in &self.edges {
            unsafe {
                if *mon == self.hmon {
                    let _ = ShowWindow(*h, SW_HIDE);
                } else {
                    let _ = SetWindowPos(*h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
                }
            }
        }
    }

    pub fn is_edge(&self, hwnd: HWND) -> bool {
        self.edges.iter().any(|e| e.0 == hwnd)
    }

    /// Mensagens das faixinhas da borda.
    pub fn handle_edge(&mut self, hwnd: HWND, msg: u32) -> Option<LRESULT> {
        let mon = self.edges.iter().find(|e| e.0 == hwnd)?.1;
        match msg {
            WM_MOUSEMOVE => {
                if self.is_parked() {
                    return Some(LRESULT(0));
                }
                let p = cursor_pos().unwrap_or_default();
                if self.edge_since.map(|e| e.1) != Some(mon) || !near(p, self.edge_from, EDGE_TRAVEL) {
                    self.edge_since = Some((Instant::now(), mon));
                    self.edge_from = p;
                }
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
                Some(LRESULT(0))
            }
            0x02A3 /* WM_MOUSELEAVE */ => {
                if self.edge_since.is_some_and(|e| e.1 == mon) {
                    self.edge_since = None;
                }
                Some(LRESULT(0))
            }
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_PAINT => {
                // Pinta (nada) de verdade: só validar não basta numa janela em camadas.
                unsafe {
                    use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
                    let mut ps = PAINTSTRUCT::default();
                    let _ = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
                Some(LRESULT(0))
            }
            WM_ERASEBKGND => Some(LRESULT(1)),
            _ => None,
        }
    }

    /// O mouse continua largado onde estava quando a última visita acabou? O Windows manda um
    /// "o mouse se mexeu" sempre que uma janela aparece embaixo dele, mesmo parado: sem isto o
    /// dock ia e voltava entre os monitores sozinho.
    fn is_parked(&mut self) -> bool {
        let Some(q) = self.parked else { return false };
        if cursor_pos().is_some_and(|p| near(p, q, 3)) {
            return true;
        }
        self.parked = None;
        false
    }

    /// O mouse saiu do dock.
    fn mouse_left(&mut self) {
        self.mouse = None;
        self.left_at = Some(Instant::now());
        self.dirty = true;
    }

    /// Confere se o mouse está mesmo no dock: o aviso de saída se perde quando a janela muda de
    /// lugar ou de recorte embaixo dele, e o dock ficava preso aberto (desenhando) por horas.
    fn check_mouse(&mut self) {
        let Some(p) = cursor_pos() else { return };
        let now = Instant::now();
        if !self.rest.is_some_and(|(q, _)| near(p, q, 2)) {
            self.rest = Some((p, now));
        }
        self.check_at = None;
        if self.mouse.is_none() || self.dragging.is_some() || self.pressed.is_some() || self.menu_open || self.drag_over || self.demo_mouse {
            return;
        }
        let over = unsafe { WindowFromPoint(p) } == self.hwnd;
        if !over && !(self.edge_reveal && self.cursor_on_edge(self.hmon).is_some()) {
            self.mouse_left();
            return;
        }
        if self.visiting && self.preview.is_none() && self.rest.is_some_and(|(_, t)| now.duration_since(t) >= VISIT_IDLE) {
            log::info!("dock: mouse parado na borda do outro monitor; voltando para casa");
            self.parked = Some(p);
            self.mouse_left();
            return;
        }
        if !self.tracking && over {
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            self.tracking = unsafe { TrackMouseEvent(&mut tme).is_ok() };
        }
    }

    /// O mouse ainda está encostado na borda (de baixo, ou de cima no mini dock) do monitor?
    fn cursor_on_edge(&self, mon: HMONITOR) -> Option<POINT> {
        let m = sys::monitor_info(mon).rcMonitor;
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p).ok()? };
        let edge = if mon == self.hmon { self.phys_edge() } else { self.edge };
        on_edge(m, p, edge).then_some(p)
    }

    /// Mostra o dock pela borda, levando-o para aquele monitor se preciso.
    fn reveal(&mut self, mon: HMONITOR, p: POINT) {
        if mon != self.hmon && (self.slot > 0 || has_extra(mon)) {
            return;
        }
        if mon != self.hmon {
            self.move_to(mon);
        }
        self.edge_reveal = true;
        self.left_at = None;
        self.rest = Some((p, Instant::now()));
        self.mouse = Some(self.to_logical((p.x - self.win_rect.left) as f32 / self.scale, (p.y - self.win_rect.top) as f32 / self.scale));
        let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
        self.tracking = unsafe { TrackMouseEvent(&mut tme).is_ok() };
        self.force_raise();
        self.dirty = true;
    }

    /// Leva o dock (escondido) para outro monitor.
    fn move_to(&mut self, mon: HMONITOR) {
        log::info!("dock: indo para outro monitor{}", if mon == self.home { " (de volta para casa)" } else { "" });
        drop(self.preview.take());
        self.hover_item = None;
        self.mouse = None;
        self.hmon = mon;
        self.visiting = mon != self.home;
        let ic = self.ic();
        for it in &mut self.items {
            it.size.snap(ic);
        }
        self.hide.snap(1.0);
        self.win_rect = RECT::default();
        self.place();
        self.show_edges();
    }


    /// Reserva o espaço do dock na tela (janelas maximizadas param em cima dele) quando
    /// a barra do Windows está escondida e o dock não se esconde sozinho.
    fn update_appbar(&mut self) {
        // Em tela cheia o dock só se esconde e mantém o espaço (como a barra do Windows).
        let want = self.taskbar_hidden && self.autohide == AutoHide::Never;
        {
            let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
            if want && !self.appbar {
                abd.uCallbackMessage = WM_APP_DOCK_APPBAR;
                crate::tray::appbar_msg(ABM_NEW, &mut abd);
                self.appbar = true;
            }
            if !want && self.appbar {
                crate::tray::appbar_msg(ABM_REMOVE, &mut abd);
                self.appbar = false;
                self.reserved = 0;
                return;
            }
            if want {
                let m = sys::monitor_info(self.home).rcMonitor;
                let h = ((self.icon + 16.0 + BOTTOM) * sys::monitor_scale(self.home)).round() as i32;
                let (edge, rc) = match self.edge {
                    Edge::Bottom => (ABE_BOTTOM, RECT { left: m.left, top: m.bottom - h, right: m.right, bottom: m.bottom }),
                    Edge::Top => (ABE_TOP, RECT { left: m.left, top: m.top, right: m.right, bottom: m.top + h }),
                    Edge::Left => (ABE_LEFT, RECT { left: m.left, top: m.top, right: m.left + h, bottom: m.bottom }),
                    Edge::Right => (ABE_RIGHT, RECT { left: m.right - h, top: m.top, right: m.right, bottom: m.bottom }),
                };
                abd.uEdge = edge;
                abd.rc = rc;
                crate::tray::appbar_msg(ABM_QUERYPOS, &mut abd);
                match self.edge {
                    Edge::Bottom => abd.rc.top = abd.rc.bottom - h,
                    Edge::Top => abd.rc.bottom = abd.rc.top + h,
                    Edge::Left => abd.rc.right = abd.rc.left + h,
                    Edge::Right => abd.rc.left = abd.rc.right - h,
                }
                crate::tray::appbar_msg(ABM_SETPOS, &mut abd);
                self.reserved = h;
            }
        }
    }

    pub fn destroy(&mut self) {
        if self.appbar {
            {
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
                crate::tray::appbar_msg(ABM_REMOVE, &mut abd);
            }
            self.appbar = false;
        }
        unsafe {
            for (h, _) in self.edges.drain(..) {
                crate::droptarget::revoke(h);
                let _ = DestroyWindow(h);
            }
            crate::droptarget::revoke(self.hwnd);
            let _ = DeregisterShellHookWindow(self.hwnd);
            let _ = DestroyWindow(self.hwnd);
        }
        self.gfx = None;
    }

    // ---------- modelo ----------

    fn pinned_count(&self) -> usize {
        self.items.iter().filter(|i| i.pinned).count()
    }

    /// Relê as janelas abertas e distribui pelos apps.
    pub fn refresh_windows(&mut self) {
        crate::watchdog::busy(crate::watchdog::Ui::Dock);
        struct S {
            own: u32,
            out: Vec<HWND>,
        }
        unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> windows_core::BOOL {
            let s = unsafe { &mut *(lp.0 as *mut S) };
            if apps::is_app_window(h, s.own) {
                s.out.push(h);
            }
            TRUE
        }
        let mut s = S { own: self.own_pid, out: Vec::new() };
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut _ as isize));
        }
        let alive: std::collections::HashSet<isize> = s.out.iter().map(|h| h.0 as isize).collect();
        self.cache.retain(|k, _| alive.contains(k));
        for it in &mut self.items {
            it.windows.clear();
        }
        for h in s.out {
            let w = self.cache.entry(h.0 as isize).or_insert_with(|| apps::describe(h)).clone();
            match self.items.iter_mut().find(|i| i.app.owns(&w)) {
                Some(it) => it.windows.push(h),
                None => {
                    let mut it = Item::new(AppRef::from_window(&w), false, self.ic(), false);
                    it.windows.push(h);
                    log::info!("dock: app aberto {}", it.app.name);
                    log::debug!("dock:   exe={:?} id={:?}", w.exe, w.aumid);
                    self.items.push(it);
                }
            }
        }
        for it in &mut self.items {
            it.badge = it
                .windows
                .iter()
                .filter_map(|h| self.cache.get(&(h.0 as isize)))
                .filter_map(|w| apps::badge_count(&w.title, &it.app.name))
                .max()
                .unwrap_or(0);
            if let (Some((at, before)), Some(h)) = (it.launched, it.windows.first().copied()) {
                it.launched = None;
                // Abriu atrás das outras ou fora da tela: traz, se o usuário não foi para outra janela.
                let fg = unsafe { GetForegroundWindow() }.0 as isize;
                if at.elapsed() < Duration::from_secs(20) && (fg == before || fg == h.0 as isize || fg == 0) {
                    apps::activate(h);
                }
            }
            if !it.windows.is_empty() {
                // A janela chegou: o pulinho termina no próximo pouso (sem "teleportar" para o chão)
                // e o ícone dá um "pop" curto de confirmação.
                if let Some(until) = it.bounce_until {
                    let t = it.bounce_start.elapsed().as_secs_f32();
                    let land = it.bounce_start + Duration::from_secs_f32((t / BOUNCE_HOP).ceil().max(1.0) * BOUNCE_HOP);
                    if land < until {
                        it.bounce_until = Some(land);
                        it.press.velocity += 1.6;
                    }
                }
                if it.removing() {
                    it.appear.target = 1.0;
                }
            } else {
                it.attention = false;
                if !it.pinned {
                    it.appear.target = 0.0;
                }
            }
        }
        self.dirty = true;
    }

    /// Arquivos soltos no dock: em cima de um app, abre com ele; em cima de uma pasta
    /// fixada, copia para ela; no resto do dock, fixa cada um (atalho, programa, pasta ou arquivo).
    fn drop_files(&mut self, files: Vec<std::path::PathBuf>, on: Option<usize>, settings: &mut Settings) {
        if files.is_empty() {
            return;
        }
        let on = on.filter(|&i| !self.items.get(i).is_some_and(is_all_apps));
        if let Some(it) = on.and_then(|i| self.items.get(i)) {
            let target = std::path::Path::new(&it.app.launch);
            if !it.app.launch.contains('?') && target.is_dir() {
                if is_group(&it.app.launch) {
                    // Grupo de apps: atalhos são copiados; programas viram atalhos.
                    let (links, others): (Vec<_>, Vec<_>) = files.iter().cloned().partition(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")));
                    if !links.is_empty() {
                        crate::shelf::copy_into(&links, target);
                    }
                    for f in &others {
                        crate::apps::make_shortcut(f, target);
                    }
                    log::info!("dock: {} app(s) no grupo {}", files.len(), it.app.name);
                    if let Some(g) = on.and_then(|i| self.items.get_mut(i)) {
                        g.icon_tried = false;
                    }
                    self.dirty = true;
                    return;
                }
                log::info!("dock: copiando {} arquivo(s) para a pasta {}", files.len(), it.app.name);
                crate::shelf::copy_into(&files, target);
                return;
            }
            let launchers = files.iter().all(|f| {
                let e = f.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
                e == "lnk" || e == "exe" || f.is_dir()
            });
            let program = it.app.exe.as_deref().filter(|e| e.ends_with(".exe") && std::path::Path::new(e).exists()).map(String::from);
            if let (Some(program), false) = (program, launchers) {
                crate::apps::open_with(&program, &files);
                return;
            }
        }
        let mut at = on.filter(|i| *i < self.pinned_count()).unwrap_or(self.pinned_count());
        let mut added = 0;
        for f in files {
            let launch = f.to_string_lossy().to_string();
            if self.items.iter().any(|it| it.pinned && it.app.launch.eq_ignore_ascii_case(&launch)) {
                continue;
            }
            // Se o app já está aberto (sem fixar), fixa o item existente em vez de duplicar.
            let app = AppRef::from_launch(&launch);
            if let Some(j) = self.items.iter().position(|it| !it.pinned && it.app.exe.is_some() && it.app.exe == app.exe) {
                let mut x = self.items.remove(j);
                x.pinned = true;
                x.app = app;
                self.items.insert(at.min(self.items.len()), x);
            } else {
                let mut x = Item::new(app, true, self.ic(), false);
                x.appear.target = 1.0;
                self.items.insert(at, x);
            }
            log::info!("dock: fixado ao soltar {launch}");
            at += 1;
            added += 1;
        }
        if added > 0 {
            crate::sounds::play(crate::sounds::Sound::Pin);
            self.save_pins(settings);
            self.dirty = true;
        }
    }

    /// Fixa um app no fim dos fixados (pela grade de todos os apps). Já fixado: não repete.
    pub fn pin_launch(&mut self, launch: &str, settings: &mut Settings) {
        let app = AppRef::from_launch(launch);
        let same = |it: &Item| it.app.launch.eq_ignore_ascii_case(launch) || (app.aumid.is_some() && it.app.aumid == app.aumid);
        if self.items.iter().any(|it| it.pinned && same(it)) {
            return;
        }
        let at = self.pinned_count();
        crate::sounds::play(crate::sounds::Sound::Pin);
        match self.items.iter().position(|it| !it.pinned && same(it)) {
            Some(j) => {
                let mut x = self.items.remove(j);
                x.pinned = true;
                x.app = app;
                self.items.insert(at.min(self.items.len()), x);
            }
            None => {
                let mut x = Item::new(app, true, self.ic(), false);
                x.appear.target = 1.0;
                self.items.insert(at.min(self.items.len()), x);
            }
        }
        log::info!("dock: fixado pela grade {launch}");
        self.save_pins(settings);
        self.region = None;
        self.dirty = true;
    }

    /// Outro dock mudou os fixados: fica igual (sem mexer num arrastar em andamento).
    pub fn sync_pins(&mut self, settings: &Settings) {
        if self.dragging.is_some() || self.pressed.is_some() || self.menu_open {
            return;
        }
        let Some(saved) = settings.get("dock_fixados") else { return };
        let mine: Vec<&str> = self.items.iter().filter(|i| i.pinned && !i.removing()).map(|i| i.app.launch.as_str()).filter(|s| !s.is_empty()).collect();
        if mine.join("|") == saved {
            return;
        }
        let pins: Vec<String> = saved.split('|').filter(|p| !p.is_empty()).map(String::from).collect();
        self.load_pins(&pins);
        self.custom_icons = parse_custom_icons(settings.get("dock_icones"));
        self.dirty = true;
    }

    /// Ícones trocados ou pacote mudado em outro dock.
    pub fn sync_icons(&mut self, settings: &Settings) {
        let custom = parse_custom_icons(settings.get("dock_icones"));
        let pack = settings.get("dock_pacote_icones").filter(|s| !s.is_empty()).map(String::from);
        if custom != self.custom_icons || pack != self.icon_pack {
            self.custom_icons = custom;
            self.icon_pack = pack;
            self.reload_icons();
        }
    }

    pub fn home(&self) -> HMONITOR {
        self.home
    }

    /// Pode sincronizar agora (nada sendo arrastado, menu fechado)?
    pub fn is_busy(&self) -> bool {
        self.dragging.is_some() || self.pressed.is_some() || self.menu_open
    }

    /// Corpo do dock na tela, sem a folga da captura (para quem se apoia nele), e a borda dele.
    /// `None`: escondido ou em outra forma (mini dock).
    pub fn resting_place(&self) -> Option<(RECT, Edge)> {
        if self.hide.value > 0.5 || self.mini_now() || self.game {
            return None;
        }
        let b = self.body_shape();
        let (l, t) = (self.win_rect.left + b.x as i32, self.win_rect.top + b.y as i32);
        Some((RECT { left: l, top: t, right: l + b.w as i32, bottom: t + b.h as i32 }, self.edge))
    }

    fn set_pref(&self, settings: &mut Settings, key: &str, value: &str) {
        settings.set(&slot_key(self.slot, key), value);
    }

    /// Lugar (na tela) do ícone para onde a janela voa e a borda onde o dock está.
    fn fly_to(&self, h: HWND) -> Option<(RECT, Edge)> {
        self.icon_rect_for(h).map(|r| (r, self.phys_edge()))
    }

    /// Minimiza com o efeito gênio (ou do jeito comum, se não der).
    pub fn minimize(&self, h: HWND) {
        let flew = self.minimize_to_icon && self.fly_to(h).is_some_and(|(r, e)| crate::genie::minimize(crate::app::main_hwnd(), h, r, e, self.prints));
        if !flew {
            apps::minimize(h);
        }
    }

    /// Traz a janela: minimizada, sai do ícone com o efeito gênio.
    pub fn bring(&self, h: HWND) {
        let flew = self.minimize_to_icon && self.fly_to(h).is_some_and(|(r, e)| crate::genie::restore(crate::app::main_hwnd(), h, r, e, self.prints));
        if !flew {
            apps::activate(h);
        }
    }

    fn save_pins(&self, settings: &mut Settings) {
        let v: Vec<&str> = self.items.iter().filter(|i| i.pinned).map(|i| i.app.launch.as_str()).filter(|s| !s.is_empty()).collect();
        settings.set("dock_fixados", &v.join("|"));
        settings.save_later();
    }

    // ---------- geometria (DIP, relativo à janela) ----------

    fn body_h(&self) -> f32 {
        if self.mini_now() { MINI_ICON + 10.0 } else { self.icon + 16.0 }
    }

    /// Parte de baixo do corpo, já com o deslize de esconder (no mini dock, desliza para cima).
    fn body_bottom(&self) -> f32 {
        if self.mini_now() {
            let top = MINI_TOP - self.hide.value * (self.body_h() + MINI_TOP + 6.0);
            return top + self.body_h();
        }
        let (_, h) = self.win_dip();
        h - BOTTOM + self.hide.value * (self.body_h() + BOTTOM + 6.0)
    }

    /// Índice depois do qual vai a linha separando fixados de abertos.
    fn separator_after(&self) -> Option<usize> {
        let p = self.pinned_count();
        let others = self.items.iter().filter(|i| !i.pinned && i.appear.value > 0.01).count();
        (p > 0 && others > 0).then(|| p - 1)
    }

    /// Centros dos ícones sem ampliação (para a onda não "tremer").
    fn base_centers(&self) -> Vec<f32> {
        let (w, _) = self.win_dip();
        let sep = self.separator_after();
        let mut total = PAD * 2.0 - GAP;
        for (i, it) in self.items.iter().enumerate() {
            total += (self.ic() + GAP) * it.appear.value;
            if sep == Some(i) {
                total += SEP_W;
            }
        }
        let mut x = (w - total) * 0.5 + PAD;
        let mut out = Vec::with_capacity(self.items.len());
        for (i, it) in self.items.iter().enumerate() {
            let slot = (self.ic() + GAP) * it.appear.value;
            out.push(x + self.ic() * 0.5 * it.appear.value);
            x += slot;
            if sep == Some(i) {
                x += SEP_W;
            }
        }
        out
    }

    /// Corpo do dock em repouso (início, comprimento), sem a ampliação do mouse.
    fn rest_body_span(&self) -> (f32, f32) {
        let (w, _) = self.win_dip();
        if self.full_bar && !self.mini_now() {
            return (0.0, w);
        }
        let sep = self.separator_after();
        let mut total = PAD * 2.0 - GAP;
        for (i, it) in self.items.iter().enumerate() {
            total += (self.ic() + GAP) * it.appear.target.max(it.appear.value);
            if sep == Some(i) {
                total += SEP_W;
            }
        }
        let total = total.max(self.ic() + PAD * 2.0);
        ((w - total) * 0.5, total)
    }

    /// Posições atuais: (centro x, tamanho) de cada ícone e o corpo (x, largura).
    fn layout(&self) -> (Vec<(f32, f32)>, f32, f32) {
        let (w, _) = self.win_dip();
        let sep = self.separator_after();
        // "No lugar": o espaço de cada ícone não muda; só o desenho dele cresce.
        let fixed = self.place_zoom().then(|| self.ic());
        let sizes: Vec<f32> = self.items.iter().map(|i| fixed.unwrap_or(i.size.value) * i.appear.value).collect();
        let mut total = PAD * 2.0 - GAP;
        for (i, (s, it)) in sizes.iter().zip(&self.items).enumerate() {
            total += s + GAP * it.appear.value;
            if sep == Some(i) {
                total += SEP_W;
            }
        }
        let total = total.max(self.ic() + PAD * 2.0);
        let left = (w - total) * 0.5;
        let mut x = left + PAD;
        // Estilo barra: os ícones continuam no meio, o vidro ocupa a borda toda.
        let (left, total) = if self.full_bar && !self.mini_now() { (0.0, w) } else { (left, total) };
        let mut out = Vec::with_capacity(sizes.len());
        for (i, (s, it)) in sizes.iter().zip(&self.items).enumerate() {
            out.push((x + s * 0.5, if fixed.is_some() { it.size.value * it.appear.value } else { *s }));
            x += s + GAP * it.appear.value;
            if sep == Some(i) {
                x += SEP_W;
            }
        }
        (out, left, total)
    }

    /// Onde está (na tela) o ícone do app desta janela; sem ícone, o meio do dock.
    pub fn icon_rect_for(&self, h: HWND) -> Option<RECT> {
        if self.win_rect.right <= self.win_rect.left {
            return None;
        }
        let (pos, left, total) = self.layout();
        let s = self.scale;
        let (cx, size) = match self.items.iter().position(|i| i.windows.contains(&h)) {
            Some(i) => *pos.get(i)?,
            None => (left + total * 0.5, self.ic()),
        };
        let cy = self.body_bottom() - self.body_h() * 0.5;
        let half = size * 0.5;
        let (x, y, w, h) = self.phys_rect(cx - half, cy - half, size, size);
        Some(RECT {
            left: self.win_rect.left + (x * s) as i32,
            top: self.win_rect.top + (y * s) as i32,
            right: self.win_rect.left + ((x + w) * s) as i32,
            bottom: self.win_rect.top + ((y + h) * s) as i32,
        })
    }

    /// Corpo do dock no sentido do dock (DIPs): (u, v, comprimento, espessura).
    fn body_logical(&self) -> (f32, f32, f32, f32) {
        let (_, left, total) = self.layout();
        let h = self.body_h();
        let bottom = self.body_bottom();
        // Estilo barra: encostado na borda, sem a folga de baixo.
        let bottom = if self.full_bar && !self.mini_now() { bottom + BOTTOM } else { bottom };
        (left, bottom - h, total, h)
    }

    /// Corpo do dock na janela (pixels).
    fn body_shape(&self) -> ShapeRect {
        let (u, v, w, h) = self.body_logical();
        let (x, y, w, h) = self.phys_rect(u, v, w, h);
        let s = self.scale;
        ShapeRect { x: x * s, y: y * s, w: w * s, h: h * s }
    }

    fn place_zoom(&self) -> bool {
        self.in_place && self.magnify && !self.mini_now()
    }

    /// Quanto o ícone sob o mouse cresce.
    fn mag(&self) -> f32 {
        if self.place_zoom() { MAG_PLACE } else { MAG }
    }

    /// Ícone sob o mouse.
    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let (pos, _, _) = self.layout();
        let slot = self.place_zoom().then(|| self.ic());
        let bottom = self.body_bottom();
        let pad = self.icon_pad();
        for (i, (cx, s)) in pos.iter().enumerate() {
            let top = bottom - pad - s - 6.0;
            // Crescendo no lugar, o ícone passa por cima dos vizinhos, mas o espaço de clique não.
            let s = &slot.unwrap_or(*s);
            if x >= cx - s * 0.5 - GAP * 0.5 && x <= cx + s * 0.5 + GAP * 0.5 && y >= top && y <= bottom {
                return Some(i);
            }
        }
        None
    }

    fn hovered(&self) -> bool {
        self.mouse.is_some()
    }

    fn update_targets(&mut self) {
        self.params.corner_radius = if self.mini_now() {
            12.0
        } else if self.full_bar {
            0.0
        } else {
            20.0
        };
        let base = self.base_centers();
        let mx = if self.magnify && !crate::appearance::reduced_motion() && self.dragging.is_none() && !self.mini_now() { self.mouse.map(|m| m.0) } else { None };
        let icon = self.ic();
        let place = self.place_zoom();
        for (it, c) in self.items.iter_mut().zip(base) {
            let k = mx.map(|x| if place { place_wave((x - c) / (icon + GAP)) } else { ease_wave((x - c) / (icon + GAP)) }).unwrap_or(0.0);
            it.size.target = if place { icon * (1.0 + (MAG_PLACE - 1.0) * k) } else { icon * (1.0 + (MAG - 1.0) * k * k.sqrt()) };
        }
        // Esconder: em tela cheia sempre; senão conforme o modo.
        // Em outro monitor e no mini dock: só aparece pela borda.
        let want_hidden = if self.visiting {
            true
        } else if self.mini {
            !self.mini_always
        } else {
            match self.autohide {
                AutoHide::Never => false,
                AutoHide::Smart => self.overlap,
                AutoHide::Always => true,
            }
        };
        let grace = self.left_at.is_some_and(|t| t.elapsed() < HIDE_GRACE);
        let show = self.hovered() || grace || self.dragging.is_some() || self.preview.is_some() || self.numbers;
        self.hide.target = if want_hidden && !show { 1.0 } else { 0.0 };
    }

    fn animating(&self) -> bool {
        !self.hide.is_settled()
            || self.items.iter().any(|i| {
                !i.size.is_settled() || !i.appear.is_settled() || i.bounce_until.is_some() || !i.press.is_settled() || i.ripple.is_some() || i.shake.is_some()
            })
            || self.label_since.is_some_and(|(_, t)| t.elapsed() < LABEL_FADE)
    }

    /// Quando acordar: None = dormir até chegar mensagem.
    pub fn next_wake(&mut self, now: Instant, capture_min: Duration, live: bool) -> Option<Instant> {
        if let Some(t) = self.windows_dirty {
            if now >= t {
                self.windows_dirty = None;
                self.refresh_windows();
            }
        }
        if self.left_at.is_some_and(|t| now.duration_since(t) >= HIDE_GRACE) {
            self.left_at = None;
            self.dirty = true;
        }
        // Realce do mouse acendendo/apagando com o mouse no dock.
        if self.mouse.is_some() && crate::hoverfx::busy() {
            self.dirty = true;
        }
        // Cor da música trocando (menos de 1 s, só quando a música muda).
        if crate::musictint::busy() {
            self.dirty = true;
        }
        let mut wake: Option<Instant> = self.windows_dirty;
        // Mouse encostado na borda: depois de um instante, o dock aparece (até em outro monitor).
        if let Some((t, mon)) = self.edge_since {
            let due = t + if mon == self.hmon { EDGE_DWELL } else { VISIT_DWELL };
            if now >= due {
                self.edge_since = None;
                if let Some(p) = self.cursor_on_edge(mon) {
                    self.reveal(mon, p);
                }
            } else {
                wake = Some(wake.map_or(due, |w| w.min(due)));
            }
        }
        if self.hide.value > 0.98 && self.mouse.is_none() && self.dragging.is_none() {
            if self.edge_reveal {
                self.edge_reveal = false;
                self.region = None;
            }
            // A visita a outro monitor acabou (o dock escondeu): volta para casa.
            if self.visiting && self.hide.target == 1.0 && self.edge_since.is_none() {
                self.move_to(self.home);
                // O mouse ficou onde estava: a faixa que volta para lá não chama o dock de novo.
                self.parked = cursor_pos();
            }
        }
        // Sem o aviso de saída do Windows armado: confere de vez em quando onde o mouse está.
        if self.mouse.is_some() && !self.tracking && self.dragging.is_none() {
            let t = *self.check_at.get_or_insert(now + Duration::from_millis(250));
            if now >= t {
                self.check_mouse();
            }
            if let Some(t) = self.check_at.or((self.mouse.is_some() && !self.tracking).then(|| now + Duration::from_millis(250))) {
                self.check_at = Some(t);
                wake = Some(wake.map_or(t, |w| w.min(t)));
            }
        }
        // Ícones que falharam: tenta de novo na hora marcada.
        for it in &mut self.items {
            if let Some(t) = it.icon_retry {
                if now >= t {
                    it.icon_retry = None;
                    it.icon_tried = false;
                    self.dirty = true;
                } else {
                    wake = Some(wake.map_or(t, |w| w.min(t)));
                }
            }
        }
        // Miniaturas: fecham pouco depois de o mouse sair do dock e delas.
        let inside = self.hovered() || self.preview.as_ref().is_some_and(|p| p.mouse.is_some());
        if inside {
            self.preview_away = None;
        } else if self.preview.is_some() || self.hover_item.is_some() {
            let t = *self.preview_away.get_or_insert(now);
            if now.duration_since(t) >= PREVIEW_CLOSE {
                drop(self.preview.take());
                self.hover_item = None;
                self.preview_away = None;
                self.dirty = true;
            } else {
                wake = Some(wake.map_or(t + PREVIEW_CLOSE, |w| w.min(t + PREVIEW_CLOSE)));
            }
        }
        if self.preview_changes(now) {
            self.dirty = true;
        } else if let (Some((_, t)), None) = (self.hover_item, &self.preview) {
            if self.preview_target(t + PREVIEW_DELAY).is_some() {
                let t = t + PREVIEW_DELAY;
                wake = Some(wake.map_or(t, |w| w.min(t)));
            }
        }
        if let Some(p) = &self.preview {
            if p.dirty {
                self.dirty = true;
            } else if live && p.needs_bg() {
                let t = p.last_bg() + capture_min;
                if now >= t {
                    self.dirty = true;
                } else {
                    wake = Some(wake.map_or(t, |w| w.min(t)));
                }
            }
        }
        self.update_targets();
        if self.dirty || self.animating() {
            self.note_run(now);
            return Some(now);
        }
        self.run = None;
        if let Some(t) = self.left_at {
            let t = t + HIDE_GRACE;
            wake = Some(wake.map_or(t, |w| w.min(t)));
        }
        if live && self.bg_dirty && self.hide.value < 0.99 {
            let t = self.last_bg + capture_min;
            if now >= t {
                return Some(now);
            }
            wake = Some(wake.map_or(t, |w| w.min(t)));
        }
        wake
    }

    /// Desenhando sem parar por 30 s: anota no log (uma vez) o que não sossega.
    fn note_run(&mut self, now: Instant) {
        let (t, n) = self.run.get_or_insert((now, 0));
        *n += 1;
        if self.run_logged || now.duration_since(*t) < Duration::from_secs(30) {
            return;
        }
        let n = *n;
        self.run_logged = true;
        log::warn!(
            "dock: desenhando sem parar há 30 s ({n} quadros): redesenho pedido {}, escondendo {}, ícones em movimento {}, mouse no dock {}, visitando {}, miniaturas {}, realce {}, cor da música {}",
            self.dirty,
            !self.hide.is_settled(),
            self.items.iter().filter(|i| !i.size.is_settled() || !i.appear.is_settled() || !i.press.is_settled() || i.bounce_until.is_some() || i.ripple.is_some()).count(),
            self.mouse.is_some(),
            self.visiting,
            self.preview.is_some(),
            crate::hoverfx::busy(),
            crate::musictint::busy()
        );
    }

    // ---------- desenho ----------

    fn apply_region(&mut self) {
        let s = self.scale;
        let (wpx, hpx) = self.win_px();
        let (lw, lh) = self.win_dip();
        let mini = self.mini_now();
        let m = self.mapper();
        let one = 1.0 / s;
        // Tudo calculado no sentido do dock (u, v, comprimento, espessura) e depois girado.
        let mut band: Option<(f32, f32, f32, f32)> = None;
        let (u, v, w, h, radius) = if self.hide.value > 0.98 && !self.hovered() {
            // Escondido: só uma linha de 1 pixel na borda para o mouse fazer o dock voltar.
            if mini { (0.0, 0.0, lw, one, 0) } else { (0.0, lh - one, lw, one, 0) }
        } else if self.hovered() || self.dragging.is_some() {
            // Com o mouse em cima: corpo + ícones ampliados + nome.
            let (bu, bv, bw, bh) = self.body_logical();
            let room = if self.map_edge().side() { SIDE_LABEL } else { 46.0 };
            let (top, bottom) = if mini { (bv.max(0.0), bv + bh + 40.0) } else { ((bv - (self.ic() * (self.mag() - 1.0) + room)).max(0.0), bv + bh) };
            if self.edge_reveal {
                // Faixa inteira da borda (quando apareceu pela borda): dá para deslizar até o dock.
                band = Some(if mini { (0.0, 0.0, lw, bv + bh + one) } else { (0.0, bv, lw, lh - bv) });
            }
            (bu - SIDE * 0.5, top, bw + SIDE, bottom - top + one, 0)
        } else {
            let (bu, bv, bw, bh) = self.body_logical();
            (bu, bv, bw, bh, (self.params.corner_radius * s * 2.0) as i32)
        };
        let to_px = |(x, y, w, h): (f32, f32, f32, f32)| -> (i32, i32, i32, i32) {
            let (l, t) = ((x * s).floor() as i32, (y * s).floor() as i32);
            let (r, b) = (((x + w) * s).ceil() as i32, ((y + h) * s).ceil() as i32);
            // Janela ainda sem tamanho (trocando de monitor/saindo da tela cheia): nunca pânico.
            (l.clamp(0, wpx), t.clamp(0, hpx), (r - l).clamp(1, wpx.max(1)), (b - t).clamp(1, hpx.max(1)))
        };
        let key = to_px(m.rect(u, v, w, h));
        let band = band.map(|b| to_px(m.rect(b.0, b.1, b.2, b.3))).unwrap_or((0, 0, 0, 0));
        let full = (key.0, key.1, key.2, key.3, radius, band.0 ^ (band.1 << 16), band.2 ^ (band.3 << 16));
        if self.region == Some(full) {
            return;
        }
        self.region = Some(full);
        unsafe {
            let rgn = if radius > 0 {
                // Uns pixels por fora do vidro: o recorte serrilhado não corta a borda suave.
                let m = (2.0 * s).ceil() as i32;
                CreateRoundRectRgn(key.0 - m, key.1 - m, key.0 + key.2 + m + 2, key.1 + key.3 + m + 2, radius + 2 * m, radius + 2 * m)
            } else {
                CreateRectRgn(key.0, key.1, key.0 + key.2, key.1 + key.3)
            };
            if band.2 > 0 && band.3 > 0 {
                let extra = CreateRectRgn(band.0, band.1, band.0 + band.2, band.1 + band.3);
                CombineRgn(Some(rgn), Some(rgn), Some(extra), RGN_OR);
                let _ = DeleteObject(extra.into());
            }
            SetWindowRgn(self.hwnd, Some(rgn), false);
        }
    }

    /// Retângulo do corpo na tela (para a captura do fundo).
    pub fn body_screen(&self) -> RECT {
        let b = self.body_shape();
        let pad = (24.0 * self.scale) as i32;
        RECT {
            left: self.win_rect.left + b.x as i32 - pad,
            top: self.win_rect.top + b.y as i32 - pad,
            right: self.win_rect.left + (b.x + b.w) as i32 + pad,
            bottom: self.win_rect.top + (b.y + b.h) as i32 + pad,
        }
    }

    pub fn frame(&mut self, env: &Env) -> windows_core::Result<()> {
        let now = Instant::now();
        let dt = crate::frameclock::dt(&mut self.last_frame, now);
        self.update_targets();
        let reduced_motion = crate::appearance::reduced_motion();
        if reduced_motion { self.hide.snap(self.hide.target); } else { self.hide.step(dt); }
        let held = self.pressed.filter(|_| self.dragging.is_none()).map(|p| p.0);
        for (idx, it) in self.items.iter_mut().enumerate() {
            it.press.target = if held == Some(idx) { 0.86 } else { 1.0 };
            if it.ripple.is_some_and(|t| t.elapsed() > RIPPLE) {
                it.ripple = None;
            }
            if it.shake.is_some_and(|t| reduced_motion || t.elapsed() > SHAKE) {
                it.shake = None;
            }
            if reduced_motion {
                it.size.snap(it.size.target);
                it.appear.snap(it.appear.target);
                it.press.snap(it.press.target);
                it.ripple = None;
            } else {
                it.size.step(dt);
                it.appear.step(dt);
                it.press.step(dt);
            }
            if reduced_motion || it.bounce_until.is_some_and(|t| now >= t) {
                it.bounce_until = None;
            }
        }
        // Remove de vez quem terminou de sumir.
        let before = self.items.len();
        self.items.retain(|i| !(i.removing() && i.appear.value < 0.02));
        if self.items.len() != before {
            self.pressed = None;
            self.dragging = None;
        }
        self.apply_region();
        self.render(env, now)?;
        self.dirty = false;
        self.update_preview(env, now);
        Ok(())
    }

    // ---------- miniaturas ----------

    /// O ícone cujas miniaturas devem aparecer agora.
    fn preview_target(&self, now: Instant) -> Option<usize> {
        if self.dragging.is_some() || self.pressed.is_some() || self.menu_open || self.hide.value > 0.5 || self.mini_now() {
            return None;
        }
        let (i, since) = self.hover_item?;
        let ready = self.preview.is_some() || now.duration_since(since) >= PREVIEW_DELAY;
        (ready && Some(i) != self.suppress_item && self.items.get(i).is_some_and(|it| !it.windows.is_empty())).then_some(i)
    }

    /// As miniaturas precisam abrir, trocar ou fechar?
    fn preview_changes(&self, now: Instant) -> bool {
        match (self.preview_target(now), &self.preview) {
            (Some(i), Some(p)) => p.item != i || self.items.get(i).is_some_and(|it| it.windows != p.windows),
            (Some(_), None) => true,
            (None, Some(_)) => self.preview_blocked(),
            (None, None) => false,
        }
    }

    /// Fecha as miniaturas mesmo com o mouse por perto (arrastando, menu, ícone sem janelas…).
    fn preview_blocked(&self) -> bool {
        self.dragging.is_some()
            || self.pressed.is_some()
            || self.menu_open
            || self.hide.value > 0.5
            || self.mini_now()
            || self.hover_item.is_some_and(|(i, _)| Some(i) == self.suppress_item || self.items.get(i).is_none_or(|it| it.windows.is_empty()))
    }

    fn update_preview(&mut self, env: &Env, now: Instant) {
        match self.preview_target(now) {
            Some(i) => {
                let wins = self.items[i].windows.clone();
                if !self.preview.as_ref().is_some_and(|p| p.item == i && p.windows == wins) {
                    drop(self.preview.take());
                    let (pos, _, _) = self.layout();
                    let s = self.scale;
                    // Acima do ícone ampliado e do nome dele.
                    let lift = if self.magnify { self.ic() * (self.mag() - 1.0) + 34.0 } else { 10.0 };
                    let lift = if self.map_edge().side() && self.magnify { self.ic() * (self.mag() - 1.0) + 12.0 } else { lift };
                    let (ax, ay) = self.mapper().to_phys(pos.get(i).map_or(0.0, |p| p.0), self.body_bottom() - self.body_h() - lift);
                    let anchor = POINT { x: self.win_rect.left + (ax * s) as i32, y: self.win_rect.top + (ay * s) as i32 };
                    let side = match self.phys_edge() {
                        Edge::Bottom => crate::preview::Side::Above,
                        Edge::Top => crate::preview::Side::Below,
                        Edge::Left => crate::preview::Side::Right,
                        Edge::Right => crate::preview::Side::Left,
                    };
                    match Preview::new(env.gpu, i, &wins, anchor, side, self.hmon, s, self.prints) {
                        Ok(p) => self.preview = Some(p),
                        Err(e) => log::warn!("dock: miniaturas falharam: {e}"),
                    }
                }
            }
            None if self.preview.is_some() && self.preview_blocked() => drop(self.preview.take()),
            None => {}
        }
        if let Some(p) = &mut self.preview {
            let bg = env.live && p.needs_bg() && now >= p.last_bg() + Duration::from_millis(env.quality.min_capture_interval_ms());
            if p.dirty || bg {
                if let Err(e) = p.draw(env.gpu, env.capture, env.quality) {
                    log::warn!("dock: erro nas miniaturas: {e}");
                    drop(self.preview.take());
                }
            }
        }
    }

    pub fn preview_hwnd(&self) -> Option<HWND> {
        self.preview.as_ref().map(|p| p.hwnd())
    }

    pub fn preview_screen(&self) -> Option<RECT> {
        self.preview.as_ref().map(|p| p.screen_rect())
    }

    /// A captura viu mudança atrás do dock ou das miniaturas.
    pub fn on_capture(&mut self) {
        self.bg_dirty = true;
        if let Some(p) = &mut self.preview {
            p.mark_bg_dirty();
        }
    }

    /// Mensagens da janela das miniaturas.
    pub fn handle_preview(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let p = self.preview.as_mut()?;
        let (r, action) = p.handle(msg, wp, lp);
        match action {
            preview::Action::None => {}
            preview::Action::Activate(h) => {
                self.bring(h);
                self.suppress_item = self.hover_item.map(|(i, _)| i);
                drop(self.preview.take());
            }
            preview::Action::Close(h) => {
                apps::close(h);
                self.schedule_refresh(300);
            }
            preview::Action::Menu(h) => {
                const M_MIN: usize = 1;
                const M_RESTORE: usize = 2;
                const M_MAX: usize = 3;
                const M_CLOSE: usize = 4;
                let (iconic, zoomed) = unsafe { (IsIconic(h).as_bool(), IsZoomed(h).as_bool()) };
                let cmd = unsafe {
                    let Ok(menu) = CreatePopupMenu() else { return r };
                    if iconic || zoomed {
                        let _ = AppendMenuW(menu, MF_STRING, M_RESTORE, &crate::text::tw("Restaurar"));
                        crate::menu::set_icon(menu, M_RESTORE, '\u{E923}');
                    }
                    if !iconic {
                        let _ = AppendMenuW(menu, MF_STRING, M_MIN, &crate::text::tw("Minimizar"));
                        crate::menu::set_icon(menu, M_MIN, '\u{E921}');
                    }
                    if !zoomed {
                        let _ = AppendMenuW(menu, MF_STRING, M_MAX, &crate::text::tw("Maximizar"));
                        crate::menu::set_icon(menu, M_MAX, '\u{E922}');
                    }
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, M_CLOSE, &crate::text::tw("Fechar janela"));
                    crate::menu::set_icon(menu, M_CLOSE, '\u{E711}');
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    // O dock é o dono do menu: as miniaturas podem fechar enquanto ele está aberto.
                    let c = crate::menu::track(menu, TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN, p.x, p.y, self.hwnd);
                    let _ = DestroyMenu(menu);
                    c
                };
                unsafe {
                    match cmd {
                        M_MIN => self.minimize(h),
                        M_RESTORE => {
                            let _ = ShowWindowAsync(h, SW_RESTORE);
                        }
                        M_MAX => {
                            let _ = ShowWindowAsync(h, SW_MAXIMIZE);
                        }
                        M_CLOSE => apps::close(h),
                        _ => {}
                    }
                }
                if cmd != 0 {
                    drop(self.preview.take());
                    self.schedule_refresh(300);
                }
                self.dirty = true;
                return Some(LRESULT(0));
            }
        }
        self.dirty = true;
        r
    }

    fn render(&mut self, env: &Env, now: Instant) -> windows_core::Result<()> {
        let s = self.scale;
        let shape = self.body_shape();
        let (pos, _, _) = self.layout();
        let body_bottom = self.body_bottom();
        let sep = self.separator_after();
        let hover = self.mouse.and_then(|(x, y)| self.hit(x, y));
        let hover_num = hover.and_then(|i| self.number_of(i)).filter(|n| self.alt_keys && *n < 9);
        let pulse: Option<(usize, f32)> = self
            .pulse
            .as_ref()
            .and_then(|(id, l)| self.items.iter().position(|it| !it.windows.is_empty() && plays_from(&it.app, id)).map(|i| (i, *l)));
        let nums: Vec<Option<usize>> = if self.numbers { (0..self.items.len()).map(|i| self.number_of(i).filter(|n| *n < 9)).collect() } else { Vec::new() };
        match (hover, self.label_since) {
            (Some(i), Some((j, _))) if i == j => {}
            // Passando de um app para o vizinho, a etiqueta não pisca: só troca o nome.
            (Some(i), Some(_)) => self.label_since = Some((i, now - LABEL_FADE)),
            (Some(i), None) => self.label_since = Some((i, now)),
            // No vão entre dois ícones a etiqueta some, mas o próximo nome entra sem esperar.
            (None, _) if self.mouse.is_some() => {}
            (None, _) => self.label_since = None,
        }
        let label_t = self.label_since.map_or(1.0, |(_, t)| (now.duration_since(t).as_secs_f32() / LABEL_FADE.as_secs_f32()).clamp(0.0, 1.0));
        let label_t = if crate::appearance::reduced_motion() { 1.0 } else { 1.0 - (1.0 - label_t).powi(3) };
        let fg = self.foreground;
        let body_h = self.body_h();
        // Fora do monitor de casa (sem captura de lá) e em tela cheia: vidro sem captura.
        let covered = self.slot == 0 || env.capture.and_then(|c| c.mirror()).is_some_and(|(_, m)| m.monitor == sys::monitor_info(self.hmon).rcMonitor);
        let live = env.live && covered && self.hide.value < 0.99 && !self.visiting && !self.mini;
        let mini = self.mini_now();
        let zoom_in_place = self.place_zoom();
        let slot = self.slot;
        let pad = self.icon_pad();
        let magnify = self.magnify && !crate::appearance::reduced_motion();
        let pressed = self.pressed.filter(|_| self.dragging.is_none()).map(|p| p.0);
        let fade = (1.0 - self.hide.value * 0.5).clamp(0.0, 1.0);
        let map = self.mapper();
        let side = map.edge.side();
        let pedge = self.phys_edge();
        let (pw, ph) = { let (w, h) = self.win_px(); (w as f32 / s, h as f32 / s) };

        // Ícones que ainda não foram carregados.
        let need_resize = std::mem::take(&mut self.need_resize);
        let (wpx, hpx) = self.win_px();
        let Some(g) = self.gfx.as_mut() else { return Ok(()) };
        if need_resize {
            g.surface.resize(env.gpu, wpx as u32, hpx as u32)?;
        }
        if std::mem::take(&mut self.need_fonts) {
            g.fonts = Fonts::new(&env.gpu.dwrite, s)?;
        }
        for it in &mut self.items {
            if !it.icon_tried {
                it.icon_tried = true;
                if is_all_apps(it) {
                    continue;
                }
                crate::watchdog::busy(crate::watchdog::Ui::Dock);
                let px = ((self.icon * MAG * s).ceil() as u32).clamp(32, 256);
                // Ordem: o que a pessoa escolheu, o pacote de ícones, o do próprio app.
                let custom = self.custom_icons.get(&icon_key(&it.app)).cloned();
                let pack = self.icon_pack.as_deref().and_then(|p| apps::pack_icon(p, &it.app));
                it.minis.clear();
                it.empty_group = false;
                if custom.is_none() && is_group(&it.app.launch) {
                    let mut files = apps::folder_items(&it.app.launch, 40);
                    files.sort_by_key(|f| f.0.to_lowercase());
                    let mini_px = (px / 2).max(24);
                    it.minis = files.iter().filter(|f| !f.2).filter_map(|f| apps::load_custom_icon(env.gpu, &f.1, mini_px)).take(4).collect();
                    it.empty_group = it.minis.is_empty();
                }
                // Ícones tingidos: todos na cor de destaque (o botão de todos os apps fica como está).
                let tint = (self.tinted && !is_all_apps(it)).then(|| {
                    let (r, g, b) = crate::appearance::accent();
                    ((r * 255.0) as u32) << 16 | ((g * 255.0) as u32) << 8 | (b * 255.0) as u32
                });
                it.icon = apps::tinted(tint, || {
                    custom
                        .and_then(|p| apps::load_custom_icon(env.gpu, &p, px))
                        .or_else(|| pack.and_then(|p| apps::load_custom_icon(env.gpu, &p, px)))
                        .or_else(|| apps::load_icon(env.gpu, &it.app, px))
                });
                if it.icon.is_some() || !it.minis.is_empty() || it.empty_group {
                    it.icon_fails = 0;
                } else if let Some(s) = ICON_RETRY.get(it.icon_fails as usize) {
                    log::info!("dock: sem ícone para {}; tento de novo em {s} s", it.app.name);
                    it.icon_fails += 1;
                    it.icon_retry = Some(now + Duration::from_secs(*s));
                } else {
                    log::info!("dock: sem ícone para {}", it.app.name);
                }
            }
        }

        if live && self.bg_dirty {
            if let Some(cap) = env.capture {
                if let Some((srv, mapping)) = cap.mirror() {
                    let mon = mapping.monitor;
                    let r = {
                        let b = shape;
                        let pad = (24.0 * s) as i32;
                        RECT {
                            left: self.win_rect.left + b.x as i32 - pad,
                            top: self.win_rect.top + b.y as i32 - pad,
                            right: self.win_rect.left + (b.x + b.w) as i32 + pad,
                            bottom: self.win_rect.top + (b.y + b.h) as i32 + pad,
                        }
                    };
                    let region = RECT {
                        left: r.left.max(mon.left),
                        top: r.top.max(mon.top),
                        right: r.right.min(mon.right),
                        bottom: r.bottom.min(mon.bottom),
                    };
                    if region.right > region.left && region.bottom > region.top {
                        g.glass.update_background(env.gpu, &srv, &mapping, region, env.quality)?;
                    }
                    self.bg_dirty = false;
                    self.last_bg = Instant::now();
                }
            }
        }

        let cursor = self.mouse.map(|(x, y)| map.pt_px(x, y));
        let mut params = crate::appearance::rendered(self.params);
        crate::musictint::apply(&mut params);
        // Sem captura deste monitor: o fundo desfocado vem do próprio Windows, se ele deixar.
        let light = !live && (crate::lightglass::on() || self.slot > 0) && crate::appearance::live_glass(crate::appearance::Surface::Dock);
        if self.light.update(self.hwnd, light && self.hide.value < 0.99, &[shape], params.corner_radius * s, 0.0) {
            crate::lightglass::tint(&mut params);
        }
        g.glass.composite(
            env.gpu,
            g.surface.rtv(),
            g.surface.width,
            g.surface.height,
            (self.win_rect.left, self.win_rect.top),
            shape,
            cursor,
            &params,
            live,
            s,
        );

        let d2d = &env.gpu.d2d;
        unsafe {
            d2d.SetTarget(g.surface.d2d_target());
            d2d.BeginDraw();
            let ctx = draw::Ctx { d2d, brush: &g.brush, fonts: &g.fonts, scale: s, alpha: 1.0 };
            // Linha separando fixados de abertos.
            if let Some(i) = sep {
                if let (Some(a), Some(b)) = (pos.get(i), pos.get(i + 1)) {
                    let x = ((a.0 + a.1 * 0.5) + (b.0 - b.1 * 0.5)) * 0.5;
                    let inset = if mini { 8.0 } else { 14.0 };
                    ctx.white(0.22 * fade);
                    ctx.fill_round(map.px(x - 0.5, body_bottom - body_h + inset, 1.0, body_h - inset * 2.0), 0.0);
                }
            }
            // Crescendo no lugar, o maior passa por cima dos vizinhos: é desenhado por último.
            let mut order: Vec<usize> = (0..self.items.len().min(pos.len())).collect();
            if zoom_in_place {
                order.sort_by(|a, b| pos[*a].1.total_cmp(&pos[*b].1));
            }
            for i in order {
                let (it, (cx, size)) = (&self.items[i], &pos[i]);
                if *size < 1.0 {
                    continue;
                }
                let mut bottom = body_bottom - pad;
                if let (Some(until), false) = (it.bounce_until, mini) {
                    // Pulos que vão ficando mais baixos; cada pulo é uma parábola (sobe rápido,
                    // fica um instante no alto, desce acelerando) e sempre termina no chão.
                    let t = now.duration_since(it.bounce_start).as_secs_f32();
                    if now < until {
                        let hop = (t / BOUNCE_HOP).floor();
                        let p = t / BOUNCE_HOP - hop;
                        let height = 18.0 * 0.80f32.powf(hop).max(0.35);
                        bottom -= 4.0 * p * (1.0 - p) * height;
                    }
                }
                let mut x = *cx;
                if let Some(t) = it.shake {
                    x += shake_offset(now.duration_since(t).as_secs_f32()) * size * 0.13;
                }
                let dragged = self.dragging == Some(i);
                if dragged {
                    if let Some((mx, my)) = self.mouse {
                        x = mx;
                        bottom = bottom.min(my + size * 0.5);
                    }
                }
                // Apertado: o ícone encolhe um pouquinho (resposta ao clique).
                let _down = pressed == Some(i);
                // Chave do realce deste ícone (pela posição na lista: o ícone anda com a ampliação).
                let hkey = rect(i as f32 * 3.0, -7000.0 - slot as f32 * 4.0, 1.0, 1.0);
                let hv = crate::hoverfx::level(&hkey, hover == Some(i) && !dragged);
                // Sem ampliação: o ícone sob o mouse cresce um pouco, aos poucos.
                let lift = if (!magnify || mini) && !crate::appearance::reduced_motion() { 1.0 + 0.07 * hv } else { 1.0 };
                let sz = size * it.press.value.clamp(0.7, 1.25) * lift;
                let cy = bottom - size * 0.5;
                let r = map.px(x - sz * 0.5, cy - sz * 0.5, sz, sz);
                let alpha = it.appear.value.clamp(0.0, 1.0) * if dragged { 0.85 } else { 1.0 } * fade;
                // Separador do usuário: uma linha fina no meio do espaço (mais forte sob o mouse).
                if is_sep(it) {
                    let lit = if dragged { 1.0 } else { hv };
                    ctx.white((0.24 + 0.21 * lit) * alpha);
                    let h = sz * 0.62;
                    ctx.fill_round(map.px(x - 0.75, cy - h * 0.5, 1.5, h), 0.75 * s);
                    continue;
                }
                // Onda de "abrindo": dois anéis que crescem e somem a partir do ícone.
                if let (Some(t0), false) = (it.ripple, mini) {
                    let (ex, ey) = map.pt_px(x, cy);
                    for k in 0..2 {
                        let p = ((now.saturating_duration_since(t0).as_secs_f32() - k as f32 * 0.16) / RIPPLE.as_secs_f32()).clamp(0.0, 1.0);
                        if p <= 0.0 || p >= 1.0 {
                            continue;
                        }
                        let e = 1.0 - (1.0 - p).powi(3);
                        let rad = (size * 0.5 + size * 0.42 * e) * s;
                        ctx.white(0.30 * (1.0 - p) * fade);
                        d2d.DrawEllipse(&D2D1_ELLIPSE { point: Vector2 { x: ex, y: ey }, radiusX: rad, radiusY: rad }, &g.brush, (2.0 - 1.2 * p) * s, None);
                    }
                }
                // Sombra macia embaixo do ícone (três elipses sobrepostas fazem o desfoque).
                if !mini && sz > 12.0 {
                    let (ex, ey) = map.pt_px(x, bottom - 0.5);
                    for (f, a) in [(1.0f32, 0.06f32), (0.78, 0.08), (0.56, 0.10)] {
                        ctx.color(0.0, 0.0, 0.0, a * alpha);
                        let (ra, rb) = (sz * 0.44 * f * s, (sz * 0.09 * f + 1.0) * s);
                        let (radius_x, radius_y) = if side { (rb, ra) } else { (ra, rb) };
                        d2d.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { x: ex, y: ey }, radiusX: radius_x, radiusY: radius_y }, &g.brush);
                    }
                }
                // Sem ampliação: um brilho discreto atrás do ícone sob o mouse.
                if (!magnify || mini) && hv > 0.002 {
                    let e = if mini { 3.0 } else { 5.0 };
                    ctx.white(0.13 * hv * fade);
                    ctx.fill_round(map.px(x - sz * 0.5 - e, cy - sz * 0.5 - e, sz + e * 2.0, sz + e * 2.0), (sz * 0.24 + e) * s);
                }
                // Apertado: escurece junto com a mola do aperto (sem trocar de uma vez).
                let dim = ((1.0 - it.press.value) / 0.14).clamp(0.0, 1.0) * 0.18;
                let bmp_alpha = alpha * (1.0 - dim);
                match &it.icon {
                    // Todos os apps: as quatro janelas do logo do Windows.
                    _ if is_all_apps(it) => {
                        let (w, h) = (r.right - r.left, r.bottom - r.top);
                        let side = w * 0.62;
                        let gap = side * 0.07;
                        let cell = (side - gap) / 2.0;
                        let (x0, y0) = (r.left + (w - side) * 0.5, r.top + (h - side) * 0.5);
                        ctx.color(0.25, 0.62, 1.0, bmp_alpha);
                        for k in 0..4 {
                            let (cx0, cy0) = (x0 + (k % 2) as f32 * (cell + gap), y0 + (k / 2) as f32 * (cell + gap));
                            ctx.fill_round(D2D_RECT_F { left: cx0, top: cy0, right: cx0 + cell, bottom: cy0 + cell }, cell * 0.12);
                        }
                    }
                    // Grupo de apps: quadrado de vidro com até 4 ícones dentro.
                    _ if !it.minis.is_empty() => {
                        ctx.white(0.22 * bmp_alpha);
                        ctx.fill_round(r, sz * 0.24 * s);
                        let (w, h) = (r.right - r.left, r.bottom - r.top);
                        let pad = w * 0.12;
                        let cell = (w - pad * 2.0) / 2.0;
                        let inner = cell * 0.86;
                        for (k, bmp) in it.minis.iter().enumerate() {
                            let (cx0, cy0) = (r.left + pad + (k % 2) as f32 * cell, r.top + (h - w) * 0.5 + pad + (k / 2) as f32 * cell);
                            let o = (cell - inner) * 0.5;
                            let mr = D2D_RECT_F { left: cx0 + o, top: cy0 + o, right: cx0 + o + inner, bottom: cy0 + o + inner };
                            d2d.DrawBitmap(bmp, Some(&mr), bmp_alpha, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                        }
                    }
                    // Grupo vazio: o mesmo quadrado, com 4 casinhas esperando apps.
                    _ if it.empty_group => {
                        ctx.white(0.22 * bmp_alpha);
                        ctx.fill_round(r, sz * 0.24 * s);
                        let (w, h) = (r.right - r.left, r.bottom - r.top);
                        let pad = w * 0.12;
                        let cell = (w - pad * 2.0) / 2.0;
                        let inner = cell * 0.78;
                        ctx.white(0.16 * bmp_alpha);
                        for k in 0..4 {
                            let (cx0, cy0) = (r.left + pad + (k % 2) as f32 * cell, r.top + (h - w) * 0.5 + pad + (k / 2) as f32 * cell);
                            let o = (cell - inner) * 0.5;
                            ctx.fill_round(D2D_RECT_F { left: cx0 + o, top: cy0 + o, right: cx0 + o + inner, bottom: cy0 + o + inner }, inner * 0.24);
                        }
                    }
                    Some(bmp) => {
                        // Pulso com a música: cresce um pouco com a batida, preso pela base, e ganha um brilho.
                        let r = match pulse {
                            Some((pi, l)) if pi == i => {
                                let (w, h) = (r.right - r.left, r.bottom - r.top);
                                let k = 0.09 * l;
                                ctx.accent(0.22 * l * bmp_alpha);
                                ctx.fill_round(D2D_RECT_F { left: r.left - w * 0.06, top: r.top - h * 0.06, right: r.right + w * 0.06, bottom: r.bottom + h * 0.06 }, w * 0.3);
                                D2D_RECT_F { left: r.left - w * k / 2.0, top: r.top - h * k, right: r.right + w * k / 2.0, bottom: r.bottom }
                            }
                            _ => r,
                        };
                        d2d.DrawBitmap(bmp, Some(&r), bmp_alpha, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                    }
                    None => {
                        ctx.color(0.35, 0.38, 0.45, 0.9 * bmp_alpha);
                        ctx.fill_round(r, sz * 0.22 * s);
                        ctx.color(1.0, 1.0, 1.0, 0.92 * bmp_alpha);
                        let letter: String = it.app.name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                        text::draw(d2d, if mini { &g.fonts.small } else { &g.fonts.title }, &g.brush, &letter, r);
                    }
                }
                // Alt segurado: o número do atalho numa plaquinha no canto de cima do ícone.
                if let Some(Some(n)) = nums.get(i) {
                    let d = (sz * 0.42).clamp(16.0, 24.0) * s;
                    let (bx, by) = (r.left - d * 0.2, r.top - d * 0.2);
                    ctx.color(0.0, 0.0, 0.0, 0.3 * fade);
                    ctx.fill_round(rect(bx - s, by, d + 2.0 * s, d + 2.0 * s), d * 0.32 + s);
                    ctx.color(0.08, 0.09, 0.11, 0.92 * fade);
                    ctx.fill_round(rect(bx, by, d, d), d * 0.32);
                    ctx.color(1.0, 1.0, 1.0, fade);
                    text::draw(d2d, &g.fonts.button, &g.brush, &(n + 1).to_string(), rect(bx, by, d, d));
                }
                // Não lidas: bolinha vermelha com o número no canto do ícone.
                if it.badge > 0 && !dragged {
                    let label = if it.badge > 99 { "99+".to_string() } else { it.badge.to_string() };
                    // No canto de cima à direita do ícone, já na tela (fica em pé em qualquer borda).
                    let d = (sz * 0.36).clamp(14.0, 22.0) * s;
                    let w = d + (label.chars().count().saturating_sub(1) as f32) * d * 0.38;
                    let bx = r.right - w * 0.62;
                    let by = r.top - d * 0.28;
                    ctx.color(0.0, 0.0, 0.0, 0.25 * fade);
                    ctx.fill_round(rect(bx - s, by - s, w + 2.0 * s, d + 2.0 * s), d * 0.5 + s);
                    ctx.color(0.93, 0.23, 0.21, fade);
                    ctx.fill_round(rect(bx, by, w, d), d * 0.5);
                    // Número sempre branco e centralizado na bolinha.
                    ctx.color(1.0, 1.0, 1.0, fade);
                    text::draw(d2d, &g.fonts.button, &g.brush, &label, rect(bx, by, w, d));
                }
                // Indicador de aberto: pontinhos (um por janela, até 3); o app em foco ganha um traço
                // mais longo e claro; laranja quando pede atenção.
                if !it.windows.is_empty() && !dragged {
                    let focused = it.windows.contains(&fg);
                    let n = it.windows.len().min(3) as f32;
                    let dot = if mini { 3.0 } else { 4.0 };
                    let step = dot + if mini { 2.5 } else { 3.0 };
                    let y = body_bottom - if mini { 3.5 } else { 5.5 };
                    let a = if it.attention || focused { 0.95 } else { 0.55 } * fade;
                    if it.attention {
                        ctx.color(1.0, 0.62, 0.25, a);
                    } else {
                        ctx.white(a);
                    }
                    if focused && !it.attention {
                        let w = dot * 3.0 + (n - 1.0) * step;
                        ctx.fill_round(map.px(cx - w * 0.5, y, w, dot * 0.75), dot * 0.4 * s);
                    } else {
                        let w = dot + (n - 1.0) * step;
                        for k in 0..n as usize {
                            let dx = cx - w * 0.5 + k as f32 * step;
                            ctx.fill_round(map.px(dx, y, dot, dot * 0.75), dot * 0.4 * s);
                        }
                    }
                }
            }
            // Nome do app sob o mouse (embaixo no mini dock), com a largura real do texto.
            if let (Some(i), None, false) = (hover, self.dragging, self.menu_open) {
                if let (Some(it), Some((cx, size))) = (self.items.get(i).filter(|it| !is_sep(it)), pos.get(i)) {
                    let label = if it.windows.len() > 1 { format!("{} ({})", it.app.name, it.windows.len()) } else { it.app.name.clone() };
                    // Mostra o atalho do app (Alt+1 a Alt+9).
                    let label = match hover_num {
                        Some(n) => format!("{label}   Alt+{}", n + 1),
                        None => label,
                    };
                    let u: Vec<u16> = label.encode_utf16().collect();
                    let text_w = env
                        .gpu
                        .dwrite
                        .CreateTextLayout(&u, &g.fonts.button, 4000.0, 100.0)
                        .and_then(|l| {
                            let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                            l.GetMetrics(&mut m).map(|_| m.width / s)
                        })
                        .unwrap_or(label.chars().count() as f32 * 7.2);
                    let max_w = if side { SIDE_LABEL + 40.0 } else { 360.0 };
                    // Nome comprido demais: corta com "…" em vez de vazar da etiqueta.
                    let label = if text_w + 26.0 > max_w {
                        let keep = ((label.chars().count() as f32) * (max_w - 40.0) / text_w).floor().max(4.0) as usize;
                        format!("{}…", label.chars().take(keep).collect::<String>().trim_end())
                    } else {
                        label
                    };
                    let tw = (text_w + 26.0).clamp(44.0, max_w);
                    let th = 26.0;
                    // Ao lado do ícone, do lado de dentro da tela (embaixo dele no mini dock).
                    let (ax, ay) = map.to_phys(*cx, body_bottom - pad - size - 10.0);
                    let (lx, top) = match pedge {
                        _ if mini => (cx - tw * 0.5, body_bottom + 6.0),
                        Edge::Bottom => (cx - tw * 0.5, body_bottom - pad - size - 36.0),
                        Edge::Top => (ax - tw * 0.5, ay),
                        Edge::Left => (ax, ay - th * 0.5),
                        Edge::Right => (ax - tw, ay - th * 0.5),
                    };
                    let lx = lx.clamp(4.0, (pw - tw - 4.0).max(4.0));
                    let top = top.clamp(2.0, (ph - th - 2.0).max(2.0));
                    // Aparece suave e sobe uns pixels, em direção ao lado de dentro da tela.
                    let rise = (1.0 - label_t) * 5.0;
                    let (lx, top) = match pedge {
                        _ if mini => (lx, top - rise),
                        Edge::Bottom => (lx, top + rise),
                        Edge::Top => (lx, top - rise),
                        Edge::Left => (lx - rise, top),
                        Edge::Right => (lx + rise, top),
                    };
                    let fade = fade * label_t;
                    ctx.color(0.0, 0.0, 0.0, 0.20 * fade);
                    ctx.fill_round(rect((lx - 1.0) * s, (top + 1.5) * s, (tw + 2.0) * s, th * s), 10.0 * s);
                    ctx.color(0.07, 0.08, 0.10, 0.90 * fade);
                    let lr = rect(lx * s, top * s, tw * s, th * s);
                    ctx.fill_round(lr, 9.0 * s);
                    // A etiqueta é sempre escura: contorno e texto claros também no tema claro.
                    ctx.color(1.0, 1.0, 1.0, 0.12 * fade);
                    d2d.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: lr, radiusX: 9.0 * s, radiusY: 9.0 * s }, &g.brush, 1.0, None);
                    ctx.color(1.0, 1.0, 1.0, 0.96 * fade);
                    text::draw(d2d, &g.fonts.button, &g.brush, &label, lr);
                }
            }
            let end = d2d.EndDraw(None, None);
            d2d.SetTarget(None);
            end?;
        }
        g.surface.present()?;
        self.frames += 1;
        if let Some(c) = env.capture {
            c.note_present();
        }
        Ok(())
    }

    // ---------- eventos ----------

    /// Tela cheia no monitor de casa: vira o mini dock no topo (aparece ao encostar no topo).
    /// Jogo em tela cheia exclusiva: some de vez (nada desenha por cima dele).
    pub fn set_fullscreen(&mut self, fs: bool, game: bool) {
        let game = fs && game;
        if fs == self.fullscreen && game == self.game {
            return;
        }
        self.fullscreen = fs;
        self.game = game;
        let mini = fs && !game;
        if mini != self.mini {
            self.mini = mini;
            log::info!("dock: {}", if mini { "tela cheia, mini dock no topo" } else { "de volta embaixo" });
            drop(self.preview.take());
            self.hover_item = None;
            self.mouse = None;
            self.edge_reveal = false;
            self.edge_since = None;
            if self.visiting {
                self.hmon = self.home;
                self.visiting = false;
            }
            let ic = self.ic();
            for it in &mut self.items {
                it.size.snap(ic);
            }
            self.hide.snap(1.0);
            self.win_rect = RECT::default();
            self.place();
            self.show_edges();
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, if game { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
        self.update_appbar();
        self.dirty = true;
    }

    /// Alguma janela (maximizada ou não) encosta no dock? (para o modo inteligente)
    pub fn check_overlap(&mut self) {
        self.check_mouse();
        if self.autohide != AutoHide::Smart {
            return;
        }
        let ov = unsafe {
            let fg = GetForegroundWindow();
            if fg.is_invalid() {
                return;
            }
            if !apps::is_app_window(fg, self.own_pid) {
                // Área de trabalho na frente: nada encosta. Outras janelas que não são de app
                // (avisos, menus, a barra do Windows, as do próprio Vitral) não mudam nada:
                // antes, cada aviso que roubava a frente fazia o dock aparecer e sumir de novo.
                if !matches!(apps::class_name(fg).as_str(), "Progman" | "WorkerW") {
                    return;
                }
                false
            } else {
                let mut r = RECT::default();
                if IsIconic(fg).as_bool() || GetWindowRect(fg, &mut r).is_err() {
                    false
                } else {
                    // Área do dock em repouso (sem a onda de ampliação e sem o deslize de esconder),
                    // do corpo até a borda da tela: a resposta não muda com o próprio dock se mexendo.
                    let (u, w) = self.rest_body_span();
                    let bh = self.body_h();
                    let (_, lh) = self.win_dip();
                    let (x, y, w, h) = self.phys_rect(u, lh - bh - BOTTOM, w, bh + BOTTOM);
                    let sc = self.scale;
                    let (left, top) = (self.win_rect.left + (x * sc) as i32, self.win_rect.top + (y * sc) as i32);
                    let (right, bottom) = (left + (w * sc) as i32, top + (h * sc) as i32);
                    // Margem de 2 px para não piscar quando a janela só encosta na divisa.
                    r.bottom > top + 2 && r.top < bottom - 2 && r.right > left + 2 && r.left < right - 2
                }
            }
        };
        if ov != self.overlap {
            self.overlap = ov;
            self.dirty = true;
        }
    }

    pub fn raise(&self) {
        if self.menu_open || self.game {
            return;
        }
        self.force_raise();
    }

    fn force_raise(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER);
        }
    }

    /// Apps do dock para o celular: nome, como abrir e janelas (identificador e título).
    pub fn phone_list(&self) -> Vec<(String, String, Vec<(isize, String)>)> {
        self.items
            .iter()
            .filter(|i| !is_all_apps(i) && i.minis.is_empty() && !i.empty_group && !i.removing())
            .map(|i| {
                let wins = i.windows.iter().map(|h| (h.0 as isize, self.cache.get(&(h.0 as isize)).map(|w| w.title.clone()).unwrap_or_default())).collect();
                (i.app.name.clone(), i.app.launch.clone(), wins)
            })
            .collect()
    }

    /// Posição do app para Alt+1 a Alt+9 (sem o botão de todos os apps e quem está saindo).
    fn number_of(&self, i: usize) -> Option<usize> {
        let it = self.items.get(i)?;
        if is_all_apps(it) || is_sep(it) || it.appear.target <= 0.0 {
            return None;
        }
        Some(self.items[..i].iter().filter(|x| !is_all_apps(x) && !is_sep(x) && x.appear.target > 0.0).count())
    }

    /// Mostra ou esconde os números dos apps (Alt segurado). Com o dock oculto, ele aparece.
    pub fn set_numbers(&mut self, on: bool) {
        let on = on && self.alt_keys;
        if on != self.numbers {
            self.numbers = on;
            self.dirty = true;
        }
    }

    /// Alt+número: o mesmo que clicar no n-ésimo app (abre, traz para a frente ou alterna as janelas).
    pub fn open_nth(&mut self, n: usize) {
        if let Some(i) = (0..self.items.len()).find(|&i| self.number_of(i) == Some(n)) {
            self.click(i);
            self.dirty = true;
        }
    }

    fn launch(&mut self, i: usize) {
        let Some(it) = self.items.get_mut(i) else { return };
        apps::launch(&it.app.launch);
        it.bounce_start = Instant::now();
        it.bounce_until = Some(Instant::now() + Duration::from_secs_f32(BOUNCE_HOP * 8.0));
        it.ripple = Some(Instant::now());
        it.launched = it.windows.is_empty().then(|| (Instant::now(), unsafe { GetForegroundWindow() }.0 as isize));
        self.dirty = true;
    }

    /// O Windows não abriu o app: o ícone para de pular e balança.
    pub fn launch_failed(&mut self, target: &str) {
        if let Some(it) = self.items.iter_mut().find(|i| i.app.launch == target) {
            it.bounce_until = None;
            it.ripple = None;
            it.launched = None;
            it.shake = Some(Instant::now());
            self.dirty = true;
        }
    }

    fn click(&mut self, i: usize) {
        let Some(it) = self.items.get(i) else { return };
        if is_sep(it) {
            return;
        }
        if it.windows.is_empty() && apps::is_folder(&it.app.launch) {
            self.stack(i);
            return;
        }
        if it.windows.is_empty() {
            self.launch(i);
            return;
        }
        // Uma janela que acabou de minimizar ainda pode constar como "a da frente": aí o clique
        // tem que trazê-la de volta, não minimizar de novo.
        let fg = unsafe { GetForegroundWindow() };
        let fg = if unsafe { IsIconic(fg).as_bool() } { HWND::default() } else { fg };
        let wins = it.windows.clone();
        // Janela no meio do efeito gênio: o clique inverte o sentido na hora.
        if wins.iter().any(|h| crate::genie::reverse(*h)) {
            self.dirty = true;
            return;
        }
        match wins.iter().position(|h| *h == fg) {
            // Na frente, mas fora da tela: minimizar não ajudaria ninguém.
            Some(_) if apps::is_offscreen(fg) => apps::activate(fg),
            Some(_) if wins.len() == 1 => self.minimize(fg),
            // Várias janelas e uma já está na frente: vai para a mais antiga (dá a volta em todas).
            Some(_) => apps::activate(*wins.last().unwrap()),
            None => self.bring(wins[0]),
        }
        if let Some(it) = self.items.get_mut(i) {
            it.attention = false;
        }
        self.dirty = true;
    }

    /// Mensagens da janela do dock. Devolve o que a ilha precisa fazer.
    pub fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, settings: &mut Settings) -> (Option<LRESULT>, Request) {
        let s = self.scale;
        let map = self.mapper();
        let pt = || map.to_logical((lp.0 & 0xffff) as i16 as f32 / s, ((lp.0 >> 16) & 0xffff) as i16 as f32 / s);
        let mut req = Request::None;
        let r = match msg {
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            // Arquivo sendo arrastado sobre o dock ou a borda: aparece e acompanha o ponteiro.
            m if m == crate::droptarget::WM_APP_DOCK_DRAG => {
                if wp.0 == 1 {
                    self.drag_over = false;
                    if self.mouse.is_some() {
                        self.mouse = None;
                        self.left_at = Some(Instant::now());
                        self.dirty = true;
                    }
                } else {
                    let p = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                    let mon = unsafe { windows::Win32::Graphics::Gdi::MonitorFromPoint(p, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST) };
                    if mon != self.hmon && self.slot > 0 {
                        return (Some(LRESULT(0)), Request::None);
                    }
                    if mon != self.hmon || (!self.drag_over && self.hide.value > 0.02) {
                        log::info!("dock: arquivo arrastado até a borda; mostrando");
                        self.drag_over = true;
                        self.reveal(mon, p);
                    } else {
                        self.drag_over = true;
                        self.mouse = Some(self.to_logical((p.x - self.win_rect.left) as f32 / s, (p.y - self.win_rect.top) as f32 / s));
                        self.left_at = None;
                        self.dirty = true;
                    }
                }
                Some(LRESULT(0))
            }
            m if m == crate::droptarget::WM_APP_DOCK_DROP => {
                let d = unsafe { Box::from_raw(wp.0 as *mut crate::droptarget::Dropped) };
                let (x, y) = self.to_logical((d.x - self.win_rect.left) as f32 / s, (d.y - self.win_rect.top) as f32 / s);
                self.drop_files(d.files, self.hit(x, y), settings);
                self.drag_over = false;
                self.mouse = None;
                self.left_at = Some(Instant::now());
                self.dirty = true;
                Some(LRESULT(0))
            }
            0x0233 /* WM_DROPFILES */ => {
                let (files, (px, py)) = crate::shelf::dropped_at(wp.0);
                let (x, y) = map.to_logical(px as f32 / s, py as f32 / s);
                self.drop_files(files, self.hit(x, y), settings);
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if self.mouse.is_none() && self.dragging.is_none() && self.is_parked() {
                    return (Some(LRESULT(0)), Request::None);
                }
                // Aviso repetido com o mouse parado (o Windows manda um a cada troca de recorte da
                // janela): redesenhar aqui faria o dock desenhar sem parar.
                if self.mouse == Some(pt()) && self.tracking && self.dragging.is_none() && self.left_at.is_none() {
                    return (Some(LRESULT(0)), Request::None);
                }
                if self.hide.value > 0.98 && self.mouse.is_none() && self.dragging.is_none() {
                    // Escondido: só aparece se o mouse ficar encostado na borda um instante.
                    if self.edge_since.map(|e| e.1) != Some(self.hmon) {
                        self.edge_since = Some((Instant::now(), self.hmon));
                    }
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    self.tracking = unsafe { TrackMouseEvent(&mut tme).is_ok() };
                    return (Some(LRESULT(0)), Request::None);
                }
                let (x, y) = pt();
                self.mouse = Some((x, y));
                self.left_at = None;
                // Ícone sob o mouse: depois de um instante, mostra as janelas dele.
                if let Some(i) = self.hit(x, y) {
                    if self.hover_item.map(|h| h.0) != Some(i) {
                        let since = if self.preview.is_some() { Instant::now() - PREVIEW_DELAY } else { Instant::now() };
                        self.hover_item = Some((i, since));
                        if self.suppress_item != Some(i) {
                            self.suppress_item = None;
                        }
                    }
                }
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    self.tracking = unsafe { TrackMouseEvent(&mut tme).is_ok() };
                }
                if let (Some((i, px, py)), None) = (self.pressed, self.dragging) {
                    if ((x - px).powi(2) + (y - py).powi(2)).sqrt() > DRAG_START && self.items.get(i).is_some_and(|it| it.pinned) {
                        self.dragging = Some(i);
                    }
                }
                if let Some(i) = self.dragging {
                    // Troca de lugar com o vizinho quando passa do centro dele (só entre fixados).
                    let base = self.base_centers();
                    let pinned = self.pinned_count();
                    if i + 1 < pinned && x > base[i + 1] {
                        self.items.swap(i, i + 1);
                        self.dragging = Some(i + 1);
                        self.pressed = self.pressed.map(|(_, a, b)| (i + 1, a, b));
                    } else if i > 0 && x < base[i - 1] {
                        self.items.swap(i, i - 1);
                        self.dragging = Some(i - 1);
                        self.pressed = self.pressed.map(|(_, a, b)| (i - 1, a, b));
                    }
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            0x02A3 /* WM_MOUSELEAVE */ => {
                self.tracking = false;
                if self.edge_since.is_some_and(|e| e.1 == self.hmon) {
                    self.edge_since = None;
                }
                if self.dragging.is_none() {
                    // Ainda encostado na borda (o dock acabou de aparecer embaixo dele): não saiu.
                    if self.mouse.is_some() && self.edge_reveal && self.cursor_on_edge(self.hmon).is_some() {
                        return (Some(LRESULT(0)), Request::None);
                    }
                    self.mouse = None;
                    self.left_at = Some(Instant::now());
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (x, y) = pt();
                if let Some(i) = self.hit(x, y) {
                    drop(self.preview.take());
                    self.suppress_item = Some(i);
                    self.pressed = Some((i, x, y));
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (x, y) = pt();
                unsafe {
                    let _ = ReleaseCapture();
                }
                let pressed = self.pressed.take();
                if let Some(i) = self.dragging.take() {
                    crate::sounds::play(crate::sounds::Sound::Drop);
                    let top = self.body_bottom() - self.body_h();
                    if y < top - REMOVE_ABOVE && !self.items.get(i).is_some_and(is_all_apps) {
                        if let Some(it) = self.items.get_mut(i) {
                            log::info!("dock: desafixado {}", it.app.name);
                            it.pinned = false;
                            if it.windows.is_empty() {
                                it.appear.target = 0.0;
                            } else {
                                // Continua aberto: vai para o grupo dos abertos.
                                let it = self.items.remove(i);
                                self.items.push(it);
                            }
                        }
                    }
                    self.save_pins(settings);
                } else if let Some((i, _, _)) = pressed {
                    if self.hit(x, y) == Some(i) {
                        let shift = (wp.0 & 0x0004) != 0; // MK_SHIFT
                        if self.items.get(i).is_some_and(is_all_apps) {
                            req = Request::AllApps;
                        } else if shift {
                            // Shift + clique: sempre abre uma janela nova do app.
                            self.launch(i);
                        } else {
                            self.click(i);
                        }
                    }
                }
                if !unsafe { cursor_inside(self.hwnd) } {
                    self.mouse = None;
                    self.left_at = Some(Instant::now());
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            // Rodinha sobre um app com janelas: passa de uma janela dele para a outra.
            WM_MOUSEWHEEL => {
                let down = (((wp.0 >> 16) & 0xffff) as i16) < 0;
                if let Some(i) = self.mouse.and_then(|(x, y)| self.hit(x, y)) {
                    let n = self.items.get(i).map_or(0, |it| it.windows.len());
                    if n > 0 {
                        let k = match self.wheel_cycle {
                            Some((app, k)) if app == i => {
                                if down { (k + 1) % n } else { (k + n - 1) % n }
                            }
                            _ => 0,
                        };
                        self.wheel_cycle = Some((i, k));
                        if let Some(h) = self.items[i].windows.get(k).copied() {
                            apps::activate(h);
                        }
                        self.dirty = true;
                    }
                }
                Some(LRESULT(0))
            }
            WM_MBUTTONUP => {
                let (x, y) = pt();
                if let Some(i) = self.hit(x, y) {
                    if self.items.get(i).is_some_and(is_all_apps) {
                        req = Request::AllApps;
                    } else {
                        self.launch(i);
                    }
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONUP => {
                let (x, y) = pt();
                let on = self.hit(x, y).filter(|&i| !self.items.get(i).is_some_and(is_all_apps));
                req = self.menu(on, settings);
                Some(LRESULT(0))
            }
            m if m == WM_APP_DOCK_APPBAR => {
                // A posição de alguma barra mudou: ajusta a reserva de espaço.
                if wp.0 as u32 == windows::Win32::UI::Shell::ABN_POSCHANGED {
                    self.update_appbar();
                }
                Some(LRESULT(0))
            }
            m if m == self.shell_msg && self.shell_msg != 0 => {
                let code = wp.0 as u32;
                // "Para onde esta janela minimiza?" (HSHELL_GETMINRECT): o ícone dela no dock.
                // Assim a própria animação do Windows voa até o dock e volta dele.
                // Cada janela voa para o dock do monitor dela.
                let ours = |h: HWND| {
                    let mon = unsafe {
                        use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromRect, MonitorFromWindow};
                        match IsIconic(h).as_bool().then(|| crate::minfx::restored_rect(h)).flatten() {
                            Some(r) => MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST),
                            None => MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST),
                        }
                    };
                    if self.slot > 0 { mon == self.home } else { !has_extra(mon) }
                };
                if code == 5 && lp.0 != 0 && self.minimize_to_icon && unsafe { ours(*(lp.0 as *const HWND)) } {
                    #[repr(C)]
                    struct ShellHookInfo {
                        hwnd: HWND,
                        rc: RECT,
                    }
                    let info = unsafe { &mut *(lp.0 as *mut ShellHookInfo) };
                    if let Some(rc) = self.icon_rect_for(info.hwnd) {
                        let h = info.hwnd;
                        info.rc = rc;
                        // Com a animação do Windows ligada, ela mesma faz o voo (ida e volta) até o ícone.
                        // O Windows pergunta já no estado novo: minimizada = indo para o dock (o efeito voa
                        // do lugar dela até o ícone); não minimizada = voltando (o próprio Windows anima a
                        // volta a partir do ícone, e o efeito não pode voar na direção contrária).
                        unsafe {
                            if !crate::appearance::reduced_motion() && IsIconic(h).as_bool() && !crate::minfx::native_animation() && !crate::genie::flying(h) {
                                if let Some(from) = crate::minfx::restored_rect(h) {
                                    crate::minfx::play(h, from, rc);
                                }
                            }
                        }
                        return (Some(LRESULT(1)), Request::None);
                    }
                    return (Some(LRESULT(0)), Request::None);
                }
                let h = HWND(lp.0 as *mut _);
                match code {
                    // Janela nova, fechada, título mudou.
                    1 | 2 | 6 => {
                        if code == 6 {
                            if let Some(w) = self.cache.get_mut(&(h.0 as isize)) {
                                w.title = apps::window_title(h);
                            }
                        }
                        self.schedule_refresh(if code == 6 { 400 } else { 60 });
                    }
                    // Janela ativada.
                    4 | 0x8004 => {
                        self.foreground = h;
                        if let Some(it) = self.items.iter_mut().find(|i| i.windows.contains(&h)) {
                            it.attention = false;
                            // A ativa vai para a frente da lista do app.
                            if let Some(p) = it.windows.iter().position(|x| *x == h) {
                                let w = it.windows.remove(p);
                                it.windows.insert(0, w);
                            }
                        } else {
                            self.schedule_refresh(60);
                        }
                        self.check_overlap();
                        self.dirty = true;
                    }
                    // Pedindo atenção.
                    0x8006 => {
                        if let Some(it) = self.items.iter_mut().find(|i| i.windows.contains(&h)) {
                            it.attention = h != self.foreground;
                            self.dirty = true;
                        }
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                // Trocar de monitor manda vários avisos seguidos: o app chama `apply_display` uma vez só.
                if msg == WM_DISPLAYCHANGE {
                    self.display_pending = true;
                } else if !self.display_pending {
                    self.place();
                }
                Some(LRESULT(0))
            }
            WM_DPICHANGED if self.placing => Some(LRESULT(0)),
            WM_DPICHANGED => {
                self.scale = (wp.0 & 0xffff) as f32 / 96.0;
                self.win_rect = RECT::default();
                self.place();
                self.need_fonts = true;
                for it in &mut self.items {
                    it.icon_tried = false;
                }
                Some(LRESULT(0))
            }
            _ => None,
        };
        (r, req)
    }

    /// Demonstração: mouse parado em cima do dock (fração da largura do corpo).
    pub fn demo_hover(&mut self, frac: f32) {
        let (_, left, total) = self.layout();
        let y = self.body_bottom() - self.body_h() * 0.5;
        self.mouse = Some((left + total * frac, y));
        self.tracking = true;
        self.demo_mouse = true;
        self.dirty = true;
    }

    pub fn schedule_refresh(&mut self, ms: u64) {
        let t = Instant::now() + Duration::from_millis(ms);
        self.windows_dirty = Some(self.windows_dirty.map_or(t, |w| w.min(t)));
    }

    /// Aviso de janela escondida/mostrada pelo Windows (apps da loja, outras áreas de trabalho).
    pub fn on_cloak_change(&mut self) {
        self.schedule_refresh(120);
    }

    fn save_custom_icons(&self, settings: &mut Settings) {
        let mut v: Vec<String> = self.custom_icons.iter().map(|(a, b)| format!("{a}>{b}")).collect();
        v.sort();
        settings.set("dock_icones", &v.join("|"));
        settings.save_later();
    }

    /// Carrega os ícones de novo (trocou o ícone ou o pacote).
    fn reload_icons(&mut self) {
        for it in &mut self.items {
            it.icon = None;
            it.icon_tried = false;
        }
        self.dirty = true;
    }

    /// Abre um menu do lado de dentro do dock, sem cobrir os ícones; devolve o escolhido.
    fn popup(&mut self, menu: HMENU) -> usize {
        unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let b = self.body_shape();
            let (bl, bt) = (self.win_rect.left + b.x as i32, self.win_rect.top + b.y as i32);
            let (br, bb) = (bl + b.w as i32, bt + b.h as i32);
            let gap = (4.0 * self.scale) as i32;
            let _ = SetForegroundWindow(self.hwnd);
            self.menu_open = true;
            // Redesenha já (sem o nome do app sob o mouse), senão ele fica por cima do menu.
            drop(self.preview.take());
            self.hover_item = None;
            if let Some(e) = crate::app::menu_env() {
                let live = e.capture.is_some() && crate::appearance::live_glass(crate::appearance::Surface::Dock);
                let env = Env { gpu: e.gpu, capture: e.capture, live, quality: e.quality };
                let _ = self.frame(&env);
            }
            crate::watchdog::busy(crate::watchdog::Ui::Menu);
            let (flags, x, y) = match self.phys_edge() {
                Edge::Bottom => (TPM_CENTERALIGN | TPM_BOTTOMALIGN, p.x, p.y.min(bt - gap)),
                Edge::Top => (TPM_CENTERALIGN | TPM_TOPALIGN, p.x, p.y.max(bb + gap)),
                Edge::Left => (TPM_LEFTALIGN | TPM_VCENTERALIGN, p.x.max(br + gap), p.y),
                Edge::Right => (TPM_RIGHTALIGN | TPM_VCENTERALIGN, p.x.min(bl - gap), p.y),
            };
            let c = crate::menu::track(menu, TPM_RIGHTBUTTON | flags, x, y, self.hwnd);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            self.menu_open = false;
            self.dirty = true;
            c
        }
    }

    /// Pasta fixada: mostra os arquivos (mais recentes primeiro), como uma pilha.
    fn stack(&mut self, i: usize) {
        const C_OPEN: usize = 1;
        const C_FILE: usize = 100;
        let Some(dir) = self.items.get(i).map(|it| it.app.launch.clone()) else { return };
        let group = is_group(&dir);
        let mut files = apps::folder_items(&dir, 40);
        if group {
            files.sort_by_key(|f| f.0.to_lowercase());
        }
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let open_label = if group { "Organizar o grupo…" } else { "Abrir no Explorador de Arquivos" };
            let _ = AppendMenuW(menu, MF_STRING, C_OPEN, &crate::text::tw(open_label));
            crate::menu::set_icon(menu, C_OPEN, '\u{EC50}');
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            if files.is_empty() {
                let empty = if group { "Grupo vazio: solte atalhos de apps aqui no dock" } else { "Pasta vazia" };
                let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &crate::text::tw(empty));
            }
            for (k, (name, _, is_dir)) in files.iter().enumerate() {
                let label = if name.chars().count() > 48 { format!("{}…", name.chars().take(46).collect::<String>()) } else { name.replace('&', "&&") };
                let _ = AppendMenuW(menu, MF_STRING, C_FILE + k, &windows_core::HSTRING::from(label));
                let app = group || name.to_lowercase().ends_with(".exe") || files[k].1.to_lowercase().ends_with(".lnk");
                crate::menu::set_icon(menu, C_FILE + k, if *is_dir { '\u{E8B7}' } else if app { '\u{ECAA}' } else { '\u{E8A5}' });
            }
            self.popup(menu)
        };
        if group {
            // A pasta pode ter mudado pelo Explorador: refaz o desenho do grupo.
            if let Some(it) = self.items.get_mut(i) {
                it.icon_tried = false;
            }
        }
        match cmd {
            C_OPEN => apps::launch(&dir),
            c if c >= C_FILE => {
                if let Some((_, path, _)) = files.get(c - C_FILE) {
                    apps::launch(path);
                }
            }
            _ => {}
        }
    }

    /// Troca os fixados (perfis do dock): quem tem janela aberta continua, só deixa de ser fixado.
    fn load_pins(&mut self, pins: &[String]) {
        let ic = self.ic();
        self.items.retain(|it| !it.pinned || !it.windows.is_empty());
        for it in &mut self.items {
            it.pinned = false;
        }
        let mut at = 0;
        let mut has_all = false;
        for p in pins {
            if p == ALL_APPS {
                if !has_all {
                    has_all = true;
                    self.items.insert(at.min(self.items.len()), all_apps_item(ic));
                    at += 1;
                }
                continue;
            }
            if p == SEPARATOR {
                let mut x = sep_item(ic);
                x.appear.snap(1.0);
                self.items.insert(at.min(self.items.len()), x);
                at += 1;
                continue;
            }
            let a = AppRef::from_launch(p);
            if let Some(k) = self.items.iter().position(|it| it.app.launch == a.launch || (a.exe.is_some() && it.app.exe == a.exe && it.app.aumid == a.aumid)) {
                let mut it = self.items.remove(k);
                it.pinned = true;
                it.app = a;
                self.items.insert(at.min(self.items.len()), it);
            } else {
                let mut it = Item::new(a, true, ic, false);
                it.appear.target = 1.0;
                self.items.insert(at.min(self.items.len()), it);
            }
            at += 1;
        }
        // Primeira vez: o botão de todos os apps vai no meio dos fixados.
        if !has_all {
            self.items.insert((at / 2).min(self.items.len()), all_apps_item(ic));
        }
        self.pressed = None;
        self.dragging = None;
        self.refresh_windows();
        self.region = None;
    }

    fn menu(&mut self, item: Option<usize>, settings: &mut Settings) -> Request {
        const C_WIN: usize = 1000;
        const C_NEW: usize = 1;
        const C_PIN: usize = 2;
        const C_CLOSE: usize = 3;
        const C_HIDE_NEVER: usize = 10;
        const C_HIDE_SMART: usize = 11;
        const C_HIDE_ALWAYS: usize = 12;
        const C_MAG: usize = 13;
        const C_MINI: usize = 14;
        const C_SIZE: usize = 20;
        const C_TASKBAR: usize = 30;
        const C_OFF: usize = 31;
        const C_GOOGLE: usize = 32;
        const C_ADMIN: usize = 4;
        const C_FOLDER: usize = 5;
        const C_EDGE: usize = 40;
        const C_BAR: usize = 45;
        const C_MON: usize = 80;
        const C_ICON: usize = 6;
        const C_ICON_RESET: usize = 7;
        const C_PACK_NONE: usize = 50;
        const C_PACK_FOLDER: usize = 51;
        const C_PACK: usize = 60;
        const C_ADD_FOLDER: usize = 70;
        const C_ADD_GROUP: usize = 74;
        const C_TO_GROUP: usize = 300;
        const C_PROFILE: usize = 71;
        const C_BROWSER_OPEN: usize = 100;
        const C_BROWSER_PIN: usize = 150;
        const C_RECENT: usize = 400;
        const C_SEP_ADD: usize = 8;
        const C_SEP_DEL: usize = 9;
        const C_PLACE: usize = 15;
        const C_ALL_MON: usize = 46;
        const C_FOLLOW: usize = 47;
        const C_OVERVIEW: usize = 33;
        const C_WEATHER: usize = 34;
        let mut recent: Vec<(String, String)> = Vec::new();
        let check = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
        let packs = apps::icon_packs();
        // Grupos de apps fixados no dock: (nome, pasta).
        let groups: Vec<(String, String)> =
            self.items.iter().filter(|g| g.pinned && is_group(&g.app.launch)).map(|g| (g.app.name.clone(), g.app.launch.clone())).collect();
        let browser = item
            .and_then(|i| self.items.get(i))
            .and_then(|it| it.app.exe.clone().map(|e| (e, it.app.name.clone())))
            .map(|(e, n)| (apps::browser_profiles(&e), e, n))
            .filter(|p| p.0.len() > 1);
        let profile = settings.get("dock_perfil").and_then(|p| p.parse::<usize>().ok()).unwrap_or(1).clamp(1, 3);
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return Request::None };
            if item.and_then(|i| self.items.get(i)).is_some_and(is_sep) {
                let _ = AppendMenuW(menu, MF_STRING, C_SEP_DEL, &crate::text::tw("Tirar o separador"));
                crate::menu::set_icon(menu, C_SEP_DEL, '\u{E711}');
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            if let Some(it) = item.and_then(|i| self.items.get(i)).filter(|it| !is_sep(it)) {
                for (k, h) in it.windows.iter().enumerate().take(12) {
                    let t = apps::window_title(*h);
                    let t = if t.chars().count() > 60 { format!("{}…", t.chars().take(58).collect::<String>()) } else { t };
                    let _ = AppendMenuW(menu, MF_STRING, C_WIN + k, &crate::text::tw(&t));
                }
                if !it.windows.is_empty() {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                // Arquivos abertos por último com este app (a lista do próprio Windows).
                if !is_all_apps(it) && it.minis.is_empty() && !std::path::Path::new(&it.app.launch).is_dir() {
                    recent = apps::recent_docs(&it.app, 10);
                    if !recent.is_empty() {
                        let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &crate::text::tw("Recentes"));
                        for (k, (name, _)) in recent.iter().enumerate().take(10) {
                            let label = if name.chars().count() > 50 { format!("{}…", name.chars().take(48).collect::<String>()) } else { name.clone() };
                            let _ = AppendMenuW(menu, MF_STRING, C_RECENT + k, &windows_core::HSTRING::from(label.replace('&', "&&")));
                            crate::menu::set_icon(menu, C_RECENT + k, '\u{E8A5}');
                        }
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    }
                }
                let new_label = if it.windows.is_empty() { crate::text::trf("Abrir {}", &it.app.name) } else { "Nova janela".to_string() };
                let _ = AppendMenuW(menu, MF_STRING, C_NEW, &crate::text::tw(&new_label));
                crate::menu::set_icon(menu, C_NEW, '\u{E710}');
                if apps::can_run_as_admin(&it.app.launch) {
                    let _ = AppendMenuW(menu, MF_STRING, C_ADMIN, &crate::text::tw("Executar como administrador"));
                    crate::menu::set_icon(menu, C_ADMIN, '\u{E7EF}');
                    let _ = AppendMenuW(menu, MF_STRING, C_FOLDER, &crate::text::tw("Abrir o local do arquivo"));
                    crate::menu::set_icon(menu, C_FOLDER, '\u{E838}');
                }
                if let Some((profiles, _, _)) = &browser {
                    if let (Ok(open), Ok(pin)) = (CreatePopupMenu(), CreatePopupMenu()) {
                        for (k, (name, _)) in profiles.iter().enumerate().take(40) {
                            let _ = AppendMenuW(open, MF_STRING, C_BROWSER_OPEN + k, &windows_core::HSTRING::from(name.replace('&', "&&")));
                            let _ = AppendMenuW(pin, MF_STRING, C_BROWSER_PIN + k, &windows_core::HSTRING::from(name.replace('&', "&&")));
                        }
                        let _ = AppendMenuW(menu, MF_POPUP, open.0 as usize, &crate::text::tw("Abrir com o perfil"));
                        let _ = AppendMenuW(menu, MF_POPUP, pin.0 as usize, &crate::text::tw("Fixar um perfil no dock"));
                    }
                }
                let _ = AppendMenuW(menu, MF_STRING, C_ICON, &crate::text::tw("Trocar o ícone…"));
                crate::menu::set_icon(menu, C_ICON, '\u{E790}');
                if self.custom_icons.contains_key(&icon_key(&it.app)) {
                    let _ = AppendMenuW(menu, MF_STRING, C_ICON_RESET, &crate::text::tw("Voltar ao ícone original"));
                }
                if !groups.is_empty() && !std::path::Path::new(&it.app.launch).is_dir() {
                    if let Ok(gm) = CreatePopupMenu() {
                        for (k, (name, _)) in groups.iter().enumerate().take(20) {
                            let _ = AppendMenuW(gm, MF_STRING, C_TO_GROUP + k, &windows_core::HSTRING::from(name.replace('&', "&&")));
                        }
                        let _ = AppendMenuW(menu, MF_POPUP, gm.0 as usize, &crate::text::tw("Adicionar a um grupo"));
                    }
                }
                let _ = AppendMenuW(menu, MF_STRING, C_PIN, &crate::text::tw(if it.pinned { "Tirar do dock" } else { "Fixar no dock" }));
                if it.pinned {
                    let _ = AppendMenuW(menu, MF_STRING, C_SEP_ADD, &crate::text::tw("Pôr um separador depois deste"));
                    crate::menu::set_icon(menu, C_SEP_ADD, '\u{E76F}');
                }
                match it.windows.len() {
                    0 => {}
                    1 => {
                        let _ = AppendMenuW(menu, MF_STRING, C_CLOSE, &crate::text::tw("Fechar janela"));
                        crate::menu::set_icon(menu, C_CLOSE, '\u{E711}');
                    }
                    n => {
                        let _ = AppendMenuW(menu, MF_STRING, C_CLOSE, &crate::text::tw(&format!("Fechar as {n} janelas")));
                        crate::menu::set_icon(menu, C_CLOSE, '\u{E711}');
                    }
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            if let Ok(hide) = CreatePopupMenu() {
                let _ = AppendMenuW(hide, check(self.autohide == AutoHide::Never), C_HIDE_NEVER, &crate::text::tw("Nunca"));
                let _ = AppendMenuW(hide, check(self.autohide == AutoHide::Smart), C_HIDE_SMART, &crate::text::tw("Quando uma janela encostar"));
                let _ = AppendMenuW(hide, check(self.autohide == AutoHide::Always), C_HIDE_ALWAYS, &crate::text::tw("Sempre (aparece com o mouse embaixo)"));
                let _ = AppendMenuW(menu, MF_POPUP, hide.0 as usize, &crate::text::tw("Ocultar o dock"));
            }
            if let Ok(size) = CreatePopupMenu() {
                for (k, (label, v, _)) in ICON_SIZES.iter().enumerate() {
                    let _ = AppendMenuW(size, check((self.icon - v).abs() < 0.1), C_SIZE + k, &crate::text::tw(&*label));
                }
                let _ = AppendMenuW(menu, MF_POPUP, size.0 as usize, &crate::text::tw("Tamanho dos ícones"));
            }
            let _ = AppendMenuW(menu, MF_STRING, C_ADD_FOLDER, &crate::text::tw("Fixar uma pasta (pilha de arquivos)…"));
            crate::menu::set_icon(menu, C_ADD_FOLDER, '\u{E8F4}');
            let _ = AppendMenuW(menu, MF_STRING, C_ADD_GROUP, &crate::text::tw("Novo grupo de apps"));
            crate::menu::set_icon(menu, C_ADD_GROUP, '\u{F0E2}');
            if let Ok(pr) = CreatePopupMenu() {
                for k in 1..=3usize {
                    let flag = if k == profile { MF_STRING | MF_CHECKED | MENU_ITEM_FLAGS(MFT_RADIOCHECK.0) } else { MF_STRING };
                    let _ = AppendMenuW(pr, flag, C_PROFILE + k - 1, &crate::text::tw(&crate::text::trf("Perfil {}", &k.to_string())));
                }
                let _ = AppendMenuW(menu, MF_POPUP, pr.0 as usize, &crate::text::tw("Perfis do dock"));
            }
            if let Ok(edge) = CreatePopupMenu() {
                for (k, e) in Edge::ALL.iter().enumerate() {
                    let flag = if *e == self.edge { MF_STRING | MF_CHECKED | MENU_ITEM_FLAGS(MFT_RADIOCHECK.0) } else { MF_STRING };
                    let _ = AppendMenuW(edge, flag, C_EDGE + k, &crate::text::tw(e.label()));
                }
                let _ = AppendMenuW(edge, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(edge, check(self.full_bar), C_BAR, &crate::text::tw("Estilo barra (ocupa a borda toda)"));
                let mons = sys::monitors();
                if mons.len() > 1 {
                    let _ = AppendMenuW(edge, MF_SEPARATOR, 0, PCWSTR::null());
                    let all = settings.get_bool("dock_todos_monitores", false);
                    let _ = AppendMenuW(edge, check(all), C_ALL_MON, &crate::text::tw("Um dock em cada monitor"));
                    if self.slot > 0 && SLOT_KEYS.iter().any(|k| settings.get(&slot_key(self.slot, k)).is_some_and(|v| !v.is_empty())) {
                        let _ = AppendMenuW(edge, MF_STRING, C_FOLLOW, &crate::text::tw("Usar aqui as mesmas opções do dock principal"));
                    }
                }
                // O dock extra é preso ao monitor dele; só o principal muda de lugar.
                if mons.len() > 1 && self.slot == 0 {
                    let _ = AppendMenuW(edge, MF_SEPARATOR, 0, PCWSTR::null());
                    for (k, h) in mons.iter().enumerate().take(8) {
                        let m = sys::monitor_info(*h).rcMonitor;
                        let label = crate::text::trf("Monitor {}", &(k + 1).to_string()) + &format!(" ({}×{})", m.right - m.left, m.bottom - m.top);
                        let flag = if *h == self.home { MF_STRING | MF_CHECKED | MENU_ITEM_FLAGS(MFT_RADIOCHECK.0) } else { MF_STRING };
                        let _ = AppendMenuW(edge, flag, C_MON + k, &windows_core::HSTRING::from(label));
                    }
                }
                let _ = AppendMenuW(menu, MF_POPUP, edge.0 as usize, &crate::text::tw("Posição na tela"));
            }
            if let Ok(pm) = CreatePopupMenu() {
                let _ = AppendMenuW(pm, check(self.icon_pack.is_none()), C_PACK_NONE, &crate::text::tw("Ícones dos próprios apps"));
                for (k, name) in packs.iter().enumerate().take(9) {
                    let _ = AppendMenuW(pm, check(self.icon_pack.as_deref() == Some(name)), C_PACK + k, &crate::text::tw(name));
                }
                let _ = AppendMenuW(pm, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(pm, MF_STRING, C_PACK_FOLDER, &crate::text::tw("Abrir a pasta dos pacotes…"));
                let _ = AppendMenuW(menu, MF_POPUP, pm.0 as usize, &crate::text::tw("Pacote de ícones"));
            }
            let _ = AppendMenuW(menu, check(self.magnify), C_MAG, &crate::text::tw("Ampliar ao passar o mouse"));
            if self.magnify {
                let _ = AppendMenuW(menu, check(self.in_place), C_PLACE, &crate::text::tw("Ampliar no lugar, sem mover os outros ícones"));
            }
            if let Ok(wm) = CreatePopupMenu() {
                let now = crate::dockweather::Mode::from_key(settings.get(crate::dockweather::KEY));
                for (k, m) in crate::dockweather::Mode::ALL.iter().enumerate() {
                    let flag = if *m == now { MF_STRING | MF_CHECKED | MENU_ITEM_FLAGS(MFT_RADIOCHECK.0) } else { MF_STRING };
                    let _ = AppendMenuW(wm, flag, C_WEATHER + k, &crate::text::tw(m.label()));
                }
                let _ = AppendMenuW(menu, MF_POPUP, wm.0 as usize, &crate::text::tw("Neve ou chuva no dock"));
            }
            let _ = AppendMenuW(menu, MF_STRING, C_OVERVIEW, &crate::text::tw("Visão das janelas\tCtrl+Alt+J"));
            crate::menu::set_icon(menu, C_OVERVIEW, '\u{E7C4}');
            let _ = AppendMenuW(menu, check(self.mini_always), C_MINI, &crate::text::tw("Em tela cheia: mini dock sempre à mostra no topo"));
            let _ = AppendMenuW(menu, check(self.taskbar_hidden), C_TASKBAR, &crate::text::tw("Esconder a barra de tarefas do Windows"));
            if crate::googlebar::installed() {
                let on = settings.get_bool(crate::googlebar::KEY, crate::googlebar::DEFAULT);
                let _ = AppendMenuW(menu, check(on), C_GOOGLE, &crate::text::tw("App do Google no centro da tela"));
            } else {
                let _ = AppendMenuW(menu, MF_STRING, C_GOOGLE, &crate::text::tw("Instalar o app do Google…"));
            }
            let _ = AppendMenuW(menu, MF_STRING, C_OFF, &crate::text::tw(if self.slot > 0 { "Desligar o dock neste monitor" } else { "Desligar o dock" }));
            crate::menu::set_icon(menu, C_OFF, '\u{E7E8}');
            self.popup(menu)
        };
        self.dirty = true;
        let it = item.filter(|i| *i < self.items.len());
        match cmd {
            0 => {}
            c if c >= C_WIN => {
                if let Some(h) = it.and_then(|i| self.items[i].windows.get(c - C_WIN).copied()) {
                    self.bring(h);
                }
            }
            C_NEW => {
                if let Some(i) = it {
                    self.launch(i);
                }
            }
            c if (C_RECENT..C_RECENT + 10).contains(&c) => {
                if let Some((_, path)) = recent.get(c - C_RECENT) {
                    log::info!("dock: abrindo um arquivo recente");
                    apps::launch(path);
                    if let Some(i) = it {
                        self.items[i].bounce_start = Instant::now();
                    }
                }
            }
            C_SEP_ADD => {
                if let Some(i) = it {
                    let mut x = sep_item(self.ic());
                    x.appear.snap(0.0);
                    x.appear.target = 1.0;
                    self.items.insert((i + 1).min(self.items.len()), x);
                    log::info!("dock: separador adicionado");
                    self.save_pins(settings);
                }
            }
            C_SEP_DEL => {
                if let Some(i) = it.filter(|i| self.items.get(*i).is_some_and(is_sep)) {
                    self.items.remove(i);
                    log::info!("dock: separador tirado");
                    self.save_pins(settings);
                }
            }
            C_PIN => {
                if let Some(i) = it {
                    let pinned = self.items[i].pinned;
                    let mut x = self.items.remove(i);
                    x.pinned = !pinned;
                    log::info!("dock: {} {}", if x.pinned { "fixado" } else { "desafixado" }, x.app.name);
                    if x.pinned {
                        crate::sounds::play(crate::sounds::Sound::Pin);
                    }
                    if x.pinned {
                        let at = self.pinned_count();
                        self.items.insert(at, x);
                    } else if x.windows.is_empty() {
                        x.appear.target = 0.0;
                        self.items.insert(i, x);
                    } else {
                        self.items.push(x);
                    }
                    self.save_pins(settings);
                }
            }
            c if (C_TO_GROUP..C_TO_GROUP + 20).contains(&c) => {
                if let (Some(i), Some((_, dir))) = (it, groups.get(c - C_TO_GROUP)) {
                    let app = self.items[i].app.clone();
                    apps::add_to_group(&app, std::path::Path::new(dir));
                    if let Some(g) = self.items.iter_mut().find(|g| g.app.launch == *dir) {
                        g.icon_tried = false;
                    }
                }
            }
            C_ADD_GROUP => {
                let base = vitral_core::paths::data_dir().join("grupos");
                let dir = (1..100).map(|n| base.join(crate::text::trf("Grupo {}", &n.to_string()))).find(|d| !d.exists());
                if let Some(dir) = dir {
                    if std::fs::create_dir_all(&dir).is_ok() {
                        let launch = dir.to_string_lossy().to_string();
                        let at = self.pinned_count();
                        let mut x = Item::new(AppRef::from_launch(&launch), true, self.ic(), false);
                        x.appear.target = 1.0;
                        log::info!("dock: grupo de apps criado ({})", x.app.name);
                        self.items.insert(at, x);
                        self.save_pins(settings);
                    }
                }
            }
            C_ADD_FOLDER => {
                if let Some(dir) = crate::sys::choose_folder(self.hwnd, "Escolha a pasta para fixar no dock") {
                    if !self.items.iter().any(|it| it.pinned && it.app.launch.eq_ignore_ascii_case(&dir)) {
                        let at = self.pinned_count();
                        let mut x = Item::new(AppRef::from_launch(&dir), true, self.ic(), false);
                        x.appear.target = 1.0;
                        log::info!("dock: pasta fixada {}", x.app.name);
                        self.items.insert(at, x);
                        self.save_pins(settings);
                    }
                }
            }
            c if (C_PROFILE..C_PROFILE + 3).contains(&c) => {
                let next = c - C_PROFILE + 1;
                if next != profile {
                    let current: Vec<String> = self.items.iter().filter(|i| i.pinned).map(|i| i.app.launch.clone()).filter(|s| !s.is_empty()).collect();
                    settings.set(&format!("dock_fixados_perfil{profile}"), &current.join("|"));
                    let pins: Vec<String> = match settings.get(&format!("dock_fixados_perfil{next}")) {
                        Some(s) => s.split('|').filter(|p| !p.is_empty()).map(String::from).collect(),
                        // Perfil novo: começa com uma cópia do atual.
                        None => current,
                    };
                    settings.set("dock_perfil", &next.to_string());
                    log::info!("dock: perfil {next} ({} fixados)", pins.len());
                    self.load_pins(&pins);
                    self.save_pins(settings);
                }
            }
            c if (C_BROWSER_OPEN..C_BROWSER_OPEN + 40).contains(&c) => {
                if let Some((profiles, exe, _)) = &browser {
                    if let Some((_, arg)) = profiles.get(c - C_BROWSER_OPEN) {
                        apps::launch(&format!("{exe}?{arg}"));
                    }
                }
            }
            c if (C_BROWSER_PIN..C_BROWSER_PIN + 40).contains(&c) => {
                if let Some((profiles, exe, bname)) = &browser {
                    if let Some((pname, arg)) = profiles.get(c - C_BROWSER_PIN) {
                        let launch = format!("{exe}?{arg}?{bname} — {pname}");
                        if !self.items.iter().any(|it| it.app.launch == launch) {
                            let at = self.pinned_count();
                            let mut x = Item::new(AppRef::from_launch(&launch), true, self.ic(), false);
                            x.appear.target = 1.0;
                            self.items.insert(at, x);
                            self.save_pins(settings);
                        }
                    }
                }
            }
            C_ICON => {
                if let Some(i) = it {
                    if let Some(path) = crate::sys::choose_icon(self.hwnd) {
                        let key = icon_key(&self.items[i].app);
                        log::info!("dock: ícone novo para {}", self.items[i].app.name);
                        self.custom_icons.insert(key, path);
                        self.save_custom_icons(settings);
                        self.reload_icons();
                    }
                }
            }
            C_ICON_RESET => {
                if let Some(i) = it {
                    self.custom_icons.remove(&icon_key(&self.items[i].app));
                    self.save_custom_icons(settings);
                    self.reload_icons();
                }
            }
            C_PACK_NONE => {
                self.icon_pack = None;
                settings.set("dock_pacote_icones", "");
                let _ = settings.save();
                self.reload_icons();
            }
            C_PACK_FOLDER => {
                let dir = apps::icon_packs_dir();
                let _ = std::fs::create_dir_all(dir.join("Meu pacote"));
                let readme = dir.join("LEIA-ME.txt");
                if !readme.exists() {
                    let _ = std::fs::write(&readme, vitral_core::i18n::tr(ICON_PACK_README).as_bytes());
                }
                apps::launch(&dir.to_string_lossy());
            }
            c if (C_PACK..C_PACK + 9).contains(&c) => {
                if let Some(name) = packs.get(c - C_PACK) {
                    self.icon_pack = Some(name.clone());
                    settings.set("dock_pacote_icones", name);
                    let _ = settings.save();
                    self.reload_icons();
                }
            }
            C_ADMIN => {
                if let Some(i) = it {
                    apps::launch_as_admin(&self.items[i].app.launch);
                }
            }
            C_FOLDER => {
                if let Some(i) = it {
                    apps::show_in_folder(&self.items[i].app.launch);
                }
            }
            c if (C_MON..C_MON + 8).contains(&c) => {
                if let Some(h) = sys::monitors().get(c - C_MON).copied() {
                    log::info!("dock: monitor {}", c - C_MON + 1);
                    settings.set("dock_monitor", &(c - C_MON + 1).to_string());
                    // Lembra também para esta combinação de monitores.
                    settings.set(&format!("dock_monitor@{}", crate::deskicons::monitors_key()), &(c - C_MON + 1).to_string());
                    let _ = settings.save();
                    self.set_home(h);
                }
            }
            c if (C_EDGE..C_EDGE + 4).contains(&c) => {
                let e = Edge::ALL[c - C_EDGE];
                self.set_pref(settings, "dock_borda", e.key());
                let _ = settings.save();
                self.set_edge(e, self.full_bar);
            }
            C_BAR => {
                let bar = !self.full_bar;
                self.set_pref(settings, "dock_estilo", if bar { "barra" } else { "dock" });
                let _ = settings.save();
                self.set_edge(self.edge, bar);
            }
            C_CLOSE => {
                if let Some(i) = it {
                    for h in self.items[i].windows.clone() {
                        apps::close(h);
                    }
                }
            }
            C_HIDE_NEVER | C_HIDE_SMART | C_HIDE_ALWAYS => {
                self.autohide = match cmd {
                    C_HIDE_NEVER => AutoHide::Never,
                    C_HIDE_ALWAYS => AutoHide::Always,
                    _ => AutoHide::Smart,
                };
                self.set_pref(settings, "dock_ocultar", self.autohide.key());
                let _ = settings.save();
                self.overlap = false;
                self.check_overlap();
                self.update_appbar();
            }
            C_MINI => {
                self.mini_always = !self.mini_always;
                settings.set_bool("dock_mini_sempre", self.mini_always);
                let _ = settings.save();
            }
            C_MAG => {
                self.magnify = !self.magnify;
                self.set_pref(settings, "dock_ampliacao", if self.magnify { "sim" } else { "nao" });
                let _ = settings.save();
            }
            c if (C_SIZE..C_SIZE + ICON_SIZES.len()).contains(&c) => {
                let (_, v, key) = ICON_SIZES[c - C_SIZE];
                self.icon = v;
                for it in &mut self.items {
                    it.size.snap(v);
                    it.icon = None;
                    it.icon_tried = false;
                }
                self.set_pref(settings, "dock_tamanho", key);
                let _ = settings.save();
                self.region = None;
                self.update_appbar();
            }
            C_TASKBAR => return Request::ToggleTaskbar,
            C_GOOGLE => {
                if crate::googlebar::installed() {
                    let on = !settings.get_bool(crate::googlebar::KEY, crate::googlebar::DEFAULT);
                    settings.set_bool(crate::googlebar::KEY, on);
                    let _ = settings.save();
                    return Request::Google;
                }
                crate::googlebar::open_download();
            }
            C_OFF if self.slot > 0 => return Request::TurnOffHere(self.slot),
            C_OFF => return Request::TurnOff,
            C_OVERVIEW => return Request::Overview,
            C_ALL_MON => return Request::ToggleAll,
            C_FOLLOW => {
                for k in SLOT_KEYS {
                    settings.set(&slot_key(self.slot, k), "");
                }
                let _ = settings.save();
                self.apply_preferences(settings);
            }
            C_PLACE => {
                self.in_place = !self.in_place;
                self.set_pref(settings, "dock_ampliacao_estilo", if self.in_place { "lugar" } else { "onda" });
                let _ = settings.save();
            }
            c if (C_WEATHER..C_WEATHER + crate::dockweather::Mode::ALL.len()).contains(&c) => {
                settings.set(crate::dockweather::KEY, crate::dockweather::Mode::ALL[c - C_WEATHER].key());
                let _ = settings.save();
            }
            _ => {}
        }
        Request::None
    }
}

const ICON_PACK_README: &str = "Pacotes de ícones do VitralNT\r\n\r\nCada pasta aqui é um pacote. Dentro dela, coloque imagens PNG (de preferência 256×256, com fundo transparente) ou arquivos ICO com o nome do programa: chrome.png, brave.png, explorer.png, Code.png. Também vale o nome que aparece no dock: Google Chrome.png.\r\n\r\nDepois escolha o pacote no menu do dock (botão direito → Pacote de ícones). Apps sem imagem no pacote continuam com o ícone de sempre.";

/// O mouse está dentro da janela agora?
unsafe fn cursor_inside(hwnd: HWND) -> bool {
    unsafe {
        let mut r = RECT::default();
        let mut p = POINT::default();
        GetWindowRect(hwnd, &mut r).is_ok() && GetCursorPos(&mut p).is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balanco_comeca_e_termina_parado() {
        assert_eq!(shake_offset(0.0), 0.0);
        assert_eq!(shake_offset(SHAKE.as_secs_f32()), 0.0);
        assert_eq!(shake_offset(9.0), 0.0);
        for i in 0..100 {
            assert!(shake_offset(i as f32 * 0.005).abs() <= 1.0);
        }
    }

    #[test]
    fn mouse_parado_tem_folga_pequena() {
        let p = |x, y| POINT { x, y };
        assert!(near(p(-500, 1512), p(-502, 1512), 3));
        assert!(!near(p(-500, 1512), p(-504, 1512), 3));
        assert!(!near(p(-500, 1512), p(-500, 1508), 3));
    }

    #[test]
    fn wave_is_smooth_and_bounded() {
        assert!((ease_wave(0.0) - 1.0).abs() < 1e-6);
        assert!(ease_wave(RANGE) == 0.0);
        assert!(ease_wave(RANGE * 0.5) > 0.4 && ease_wave(RANGE * 0.5) < 0.6);
        assert_eq!(ease_wave(-1.0), ease_wave(1.0));
    }

    #[test]
    fn ampliacao_no_lugar_nao_mexe_no_vizinho() {
        assert_eq!(place_wave(0.0), 1.0);
        assert_eq!(place_wave(0.3), 1.0);
        assert_eq!(place_wave(1.0), 0.0);
        assert_eq!(place_wave(-0.6), place_wave(0.6));
        assert!(place_wave(0.5) > place_wave(0.7));
    }

    #[test]
    fn cada_monitor_tem_a_sua_opcao_e_segue_o_principal_sem_ela() {
        let file = std::env::temp_dir().join(format!("vitral-slot-{}.ini", std::process::id()));
        let mut s = Settings::load_from(file.clone());
        s.set("dock_tamanho", "medio");
        s.set("dock_tamanho@m2", "grande");
        s.set_bool("dock_ampliacao", true);
        s.set("dock_ampliacao@m2", "nao");
        assert_eq!(slot_pref(&s, 0, "dock_tamanho"), Some("medio"));
        assert_eq!(slot_pref(&s, 1, "dock_tamanho"), Some("medio"));
        assert_eq!(slot_pref(&s, 2, "dock_tamanho"), Some("grande"));
        assert!(slot_bool(&s, 1, "dock_ampliacao", true));
        assert!(!slot_bool(&s, 2, "dock_ampliacao", true));
        set_slot_off(&mut s, 3);
        assert!(slot_off(&s, 3) && !slot_off(&s, 2));
        reset_slots(&mut s);
        assert_eq!(slot_pref(&s, 2, "dock_tamanho"), Some("medio"));
        assert!(slot_bool(&s, 2, "dock_ampliacao", true) && !slot_off(&s, 3));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn autohide_keys_roundtrip() {
        for a in [AutoHide::Never, AutoHide::Smart, AutoHide::Always] {
            assert_eq!(AutoHide::from_key(Some(a.key())), a);
        }
        assert_eq!(AutoHide::from_key(None), AutoHide::Smart);
    }

    #[test]
    fn edge_activation_is_one_pixel_even_on_offset_monitors() {
        let r = RECT { left: -1080, top: -320, right: 0, bottom: 1600 };
        assert!(on_edge(r, POINT { x: -60, y: 1599 }, Edge::Bottom));
        assert!(!on_edge(r, POINT { x: -60, y: 1598 }, Edge::Bottom));
        assert!(!on_edge(r, POINT { x: 0, y: 1599 }, Edge::Bottom));
        assert!(on_edge(r, POINT { x: -60, y: -320 }, Edge::Top));
        assert!(!on_edge(r, POINT { x: -60, y: -321 }, Edge::Top));
        assert!(on_edge(r, POINT { x: -1080, y: 5 }, Edge::Left));
        assert!(on_edge(r, POINT { x: -1, y: 5 }, Edge::Right));
        assert!(!on_edge(r, POINT { x: -2, y: 5 }, Edge::Right));
    }

    #[test]
    fn mapper_roundtrips_on_every_edge() {
        for edge in Edge::ALL {
            let m = Mapper { edge, th: 170.0, s: 1.5 };
            let (x, y) = m.to_phys(321.0, 77.0);
            let (u, v) = m.to_logical(x, y);
            assert!((u - 321.0).abs() < 1e-3 && (v - 77.0).abs() < 1e-3, "{edge:?}");
            assert_eq!(Edge::from_key(Some(edge.key())), edge);
        }
        // Na esquerda, quanto mais perto da borda (v maior), menor o x.
        let m = Mapper { edge: Edge::Left, th: 170.0, s: 1.0 };
        assert!(m.to_phys(0.0, 160.0).0 < m.to_phys(0.0, 100.0).0);
    }
}

/// Pasta de grupo de apps (criada pelo dock em `%APPDATA%\\Vitral\\grupos`).
fn is_group(dir: &str) -> bool {
    let base = vitral_core::paths::data_dir().join("grupos");
    std::path::Path::new(dir).parent().is_some_and(|p| p.eq(&base))
}
