//! Explorador de arquivos do Vitral: janela própria com abas, no mesmo desenho do resto.
//!
//! Só desenha o que está à vista e só quando algo muda; ler pastas, procurar, fazer miniaturas
//! e mexer em arquivos é fora da thread da tela (`work`). Fechado, não gasta nada.
//! Copiar, mover e apagar são feitos pelo próprio Windows: lixeira, janela de progresso,
//! pergunta de "substituir" e permissão de administrador são as de sempre.

mod drop;
mod model;
mod view;
mod work;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows::Win32::Graphics::DirectWrite::{IDWriteFactory, IDWriteTextLayout};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint, MonitorFromWindow};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use vitral_glass::Quality;
use vitral_render::Gpu;

use crate::glasswin::{GlassWin, panel_params};
use crate::textedit::{KeyResult, TextEdit};
use model::{By, Entry, Place};
use work::{Op, PicKey, Undo};

pub use work::{WM_APP_EXPLORER, WM_APP_FOLDER};

pub const CLASS_NAME: PCWSTR = w!("VitralNTArquivos");
/// Abrir uma pasta aqui (lParam: Box<PathBuf>; 0 = página inicial).
pub const WM_APP_OPEN: u32 = WM_APP + 74;

const TIMER_REFRESH: usize = 1;
const TIMER_LOADING: usize = 2;

const MIN_W: f32 = 640.0;
const MIN_H: f32 = 400.0;
const TABS_H: f32 = 44.0;
const TOOLS_H: f32 = 46.0;
const SIDE_W: f32 = 196.0;
const HEAD_H: f32 = 30.0;
const STATUS_H: f32 = 28.0;
const ROW_H: f32 = 32.0;
const EDGE: f32 = 6.0;
const MAX_TABS: usize = 12;
/// Miniaturas guardadas na placa (as mais antigas saem).
const MAX_PICS: usize = 220;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Close,
    Max,
    Min,
    Tab(usize),
    TabClose(usize),
    NewTab,
    Back,
    Forward,
    Up,
    Refresh,
    Crumb(usize),
    PathBox,
    Search,
    AsList,
    AsGrid,
    Side(usize),
    Header(By),
    Item(usize),
    /// O espaço vazio da lista.
    List,
    Bar,
    Caption,
}

enum Press {
    Button(Hit),
    Move { at: POINT, rect: RECT },
    Resize { at: POINT, rect: RECT, edge: (i32, i32) },
    /// Item: arrastar sai com os arquivos; soltar parado deixa só ele escolhido.
    Item { index: usize, at: (f32, f32), single: bool },
    Band { from: (f32, f32), base: HashSet<u32> },
    Bar { grab: f32 },
}

struct Tab {
    place: Place,
    back: Vec<Place>,
    forward: Vec<Place>,
}

impl Tab {
    fn new(place: Place) -> Self {
        Self { place, back: Vec::new(), forward: Vec::new() }
    }
}

struct Side {
    name: String,
    glyph: &'static str,
    place: Place,
    /// A lixeira: clicar abre a do Windows; soltar arquivos em cima apaga (dá para desfazer).
    trash: bool,
    /// Primeira de uma seção: o título dela.
    section: Option<&'static str>,
}

struct PicSlot {
    bmp: Option<ID2D1Bitmap1>,
    px: u32,
    used: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Layout {
    Details,
    Grid,
    /// Página inicial: pastas principais e discos.
    Tiles,
}

/// O que o Vitral faz por nós (fora do desenho da janela).
pub enum Out {
    QuickLook(Vec<PathBuf>),
    Convert(Vec<PathBuf>, POINT),
    Wallpaper(PathBuf),
    Save(Vec<(&'static str, String)>),
    Notice(&'static str, String),
    /// Abriu, minimizou, mudou de nome ou fechou: o dock confere as janelas.
    Changed,
}

/// O que precisa acontecer sem a janela emprestada (menus e arrastos rodam o próprio laço).
enum After {
    Menu(POINT, bool),
    Drag(Vec<PathBuf>),
    Launch(PathBuf),
    Close,
}

struct Explorer {
    win: GlassWin,
    dwrite: IDWriteFactory,
    tabs: Vec<Tab>,
    tab: usize,
    side: Vec<Side>,
    side_scroll: f32,
    entries: Vec<Entry>,
    /// Entradas à mostra, na ordem (índices de `entries`).
    shown: Vec<u32>,
    sel: HashSet<u32>,
    /// Item do teclado e começo da seleção com Shift (posições de `shown`).
    focus: Option<usize>,
    anchor: usize,
    /// Mostra o contorno do item do teclado.
    keys: bool,
    generation: u64,
    loading: Option<Instant>,
    error: Option<i32>,
    /// A lista mostra achados das subpastas.
    deep: bool,
    /// Nomes para escolher quando a lista chegar.
    want_select: Vec<String>,
    /// Renomear este assim que aparecer (pasta nova).
    want_rename: bool,
    by: By,
    desc: bool,
    hidden: bool,
    grid: bool,
    scroll: f32,
    target: f32,
    last_frame: Instant,
    /// Entrada do conteúdo ao mudar de pasta (e o lado de onde vem).
    entered: Instant,
    enter_dir: f32,
    hits: Vec<(Hit, D2D_RECT_F)>,
    hover: Option<Hit>,
    press: Option<Press>,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    last_click: Option<(Hit, Instant)>,
    band: Option<D2D_RECT_F>,
    drop_on: Option<(Place, Hit)>,
    pics: HashMap<PicKey, PicSlot>,
    /// Chegaram e viram imagem da placa no próximo quadro.
    new_pics: Vec<(PicKey, u32, Option<(u32, u32, Vec<u8>)>)>,
    kinds: HashMap<String, String>,
    tick: u32,
    layouts: HashMap<u64, IDWriteTextLayout>,
    rename: Option<(u32, TextEdit)>,
    path_edit: Option<TextEdit>,
    filter: TextEdit,
    filtering: bool,
    cut: Vec<PathBuf>,
    undo: Vec<Undo>,
    typed: (String, Option<Instant>),
    watch: Option<u32>,
    /// Número do último pedido de aviso (o que chegar de outro é desfeito).
    watch_ticket: u64,
    /// Tamanho antes de maximizar.
    restore: Option<RECT>,
    dirty: bool,
    out: Vec<Out>,
    after: Option<After>,
}

thread_local! {
    static OPEN: RefCell<Option<Explorer>> = const { RefCell::new(None) };
}

/// Como a pessoa deixou da última vez.
pub struct Prefs {
    pub grid: bool,
    pub by: String,
    pub desc: bool,
    pub hidden: bool,
    pub size: Option<(f32, f32)>,
}

/// Para reabrir igual depois que a placa de vídeo é refeita.
pub struct Session {
    places: Vec<Place>,
    tab: usize,
    rect: RECT,
}

/// Abre a janela (ou uma aba nova na que já existe).
pub fn open(gpu: &Gpu, prefs: Prefs, path: Option<PathBuf>) -> windows_core::Result<()> {
    let place = path.map_or(Place::Home, Place::Dir);
    let mut found = false;
    with(|e| {
        found = true;
        if let Some(i) = e.tabs.iter().position(|t| t.place == place) {
            e.switch_tab(i);
        } else if place != Place::Home {
            e.add_tab(place.clone());
        }
        unsafe {
            if IsIconic(e.win.hwnd).as_bool() {
                let _ = ShowWindow(e.win.hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(e.win.hwnd);
        }
    });
    if found {
        return Ok(());
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let area = crate::sys::monitor_info(hmon).rcWork;
    let s = crate::sys::monitor_scale(hmon);
    let (w, h) = prefs.size.unwrap_or((1060.0, 680.0));
    let w = ((w.max(MIN_W) * s) as i32).min(area.right - area.left - 24);
    let h = ((h.max(MIN_H) * s) as i32).min(area.bottom - area.top - 24);
    let (left, top) = ((area.left + area.right - w) / 2, (area.top + area.bottom - h) / 2);
    create(gpu, prefs, RECT { left, top, right: left + w, bottom: top + h }, s, vec![place], 0, true)
}

/// Volta como estava (placa de vídeo refeita).
pub fn reopen(gpu: &Gpu, prefs: Prefs, old: Session) -> windows_core::Result<()> {
    let c = POINT { x: (old.rect.left + old.rect.right) / 2, y: (old.rect.top + old.rect.bottom) / 2 };
    let s = crate::sys::monitor_scale(unsafe { MonitorFromPoint(c, MONITOR_DEFAULTTONEAREST) });
    create(gpu, prefs, old.rect, s, old.places, old.tab, false)
}

#[allow(clippy::too_many_arguments)]
fn create(gpu: &Gpu, prefs: Prefs, rect: RECT, s: f32, places: Vec<Place>, tab: usize, activate: bool) -> windows_core::Result<()> {
    let mut params = panel_params(12.0);
    // Janela de trabalho: quase opaca, sem captura do fundo (fica aberta por horas e aparece
    // normalmente nos prints e nas reuniões).
    params.tint = [0.05, 0.055, 0.07, 0.97];
    params.body_alpha = 1.0;
    params.cursor_radius = 160.0;
    params.cursor_intensity = 0.04;
    let mut win = GlassWin::new_class(CLASS_NAME, gpu, rect, s, true, true, params)?;
    win.set_topmost(false);
    unsafe {
        // Aparece no Alt+Tab, no dock e na barra do Windows, como qualquer programa.
        let ex = GetWindowLongPtrW(win.hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongPtrW(win.hwnd, GWL_EXSTYLE, ((ex & !(WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0)) | WS_EX_APPWINDOW.0) as isize);
        let style = GetWindowLongPtrW(win.hwnd, GWL_STYLE) as u32;
        SetWindowLongPtrW(win.hwnd, GWL_STYLE, (style | WS_MINIMIZEBOX.0 | WS_SYSMENU.0) as isize);
    }
    work::set_window(win.hwnd);
    drop::register(win.hwnd);
    let now = Instant::now();
    let mut e = Explorer {
        win,
        dwrite: gpu.dwrite.clone(),
        tabs: places.into_iter().map(Tab::new).collect(),
        tab,
        side: Vec::new(),
        side_scroll: 0.0,
        entries: Vec::new(),
        shown: Vec::new(),
        sel: HashSet::new(),
        focus: None,
        anchor: 0,
        keys: false,
        generation: 0,
        loading: None,
        error: None,
        deep: false,
        want_select: Vec::new(),
        want_rename: false,
        by: By::from_key(&prefs.by),
        desc: prefs.desc,
        hidden: prefs.hidden,
        grid: prefs.grid,
        scroll: 0.0,
        target: 0.0,
        last_frame: now,
        entered: now,
        enter_dir: 0.0,
        hits: Vec::new(),
        hover: None,
        press: None,
        mouse: None,
        tracking: false,
        last_click: None,
        band: None,
        drop_on: None,
        pics: HashMap::new(),
        new_pics: Vec::new(),
        kinds: HashMap::new(),
        tick: 0,
        layouts: HashMap::new(),
        rename: None,
        path_edit: None,
        filter: TextEdit::new("Filtrar nesta pasta", false),
        filtering: false,
        cut: Vec::new(),
        undo: Vec::new(),
        typed: (String::new(), None),
        watch: None,
        watch_ticket: 0,
        restore: None,
        dirty: true,
        out: vec![Out::Changed],
        after: None,
    };
    e.build_side();
    e.load(true);
    if activate {
        e.win.show_animated(true, 0.5, 0.5);
        unsafe {
            let _ = SetFocus(Some(e.win.hwnd));
        }
    } else {
        e.win.show(false);
    }
    OPEN.with(|o| *o.borrow_mut() = Some(e));
    Ok(())
}

pub fn close() {
    if let Some(mut e) = OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut g| g.take())) {
        e.shut();
        crate::fadeout::push(e.win, 0.5, 0.5);
    }
}

/// Fecha guardando as abas e o lugar (a placa de vídeo vai ser refeita).
pub fn suspend() -> Option<Session> {
    let mut e = OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut g| g.take()))?;
    e.shut();
    Some(Session { places: e.tabs.iter().map(|t| t.place.clone()).collect(), tab: e.tab, rect: e.restore.unwrap_or(e.win.rect) })
}

/// O Vitral está fechando: só termina depois das cópias em andamento.
pub fn wait_files() {
    work::wait_finish();
}

pub fn hwnd() -> Option<HWND> {
    OPEN.with(|o| o.try_borrow().ok().and_then(|g| g.as_ref().map(|e| e.win.hwnd)))
}

pub fn dirty() -> bool {
    OPEN.with(|o| o.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|e| e.dirty && !unsafe { IsIconic(e.win.hwnd) }.as_bool())))
}

pub fn invalidate() {
    with(|e| e.dirty = true);
}

/// O idioma, o tema ou as fontes mudaram.
pub fn relabel() {
    with(|e| {
        e.layouts.clear();
        e.build_side();
        e.dirty = true;
    });
}

fn with(f: impl FnOnce(&mut Explorer)) {
    OPEN.with(|o| {
        if let Ok(mut g) = o.try_borrow_mut() {
            if let Some(e) = g.as_mut() {
                f(e);
            }
        }
    });
}

/// Arquivos escolhidos (para a prévia rápida, o conversor e os outros atalhos do Vitral).
pub fn selection() -> Vec<PathBuf> {
    let mut v = Vec::new();
    with(|e| v = e.selected());
    v
}

pub fn folder() -> Option<PathBuf> {
    let mut p = None;
    with(|e| p = e.dir().map(Path::to_path_buf));
    p
}

pub fn frame(gpu: &Gpu, quality: Quality) {
    let mut failed = None;
    with(|e| {
        if e.dirty {
            failed = e.frame(gpu, quality).err();
        }
    });
    if let Some(err) = failed {
        log::warn!("explorador: erro ao desenhar ({err})");
        close();
    }
}

pub fn handle(msg: u32, wp: WPARAM, lp: LPARAM, gpu: Option<&Gpu>) -> (Option<LRESULT>, Vec<Out>) {
    let mut r = None;
    let mut after = None;
    let mut out = Vec::new();
    with(|e| {
        r = e.handle(msg, wp, lp, gpu);
        after = e.after.take();
        out = std::mem::take(&mut e.out);
    });
    match after {
        Some(After::Close) => {
            with(|e| {
                e.save();
                out.append(&mut e.out);
            });
            close();
            out.push(Out::Changed);
        }
        Some(After::Launch(p)) => crate::apps::launch(&p.to_string_lossy()),
        Some(After::Drag(files)) => {
            crate::dragout::drag_files(&files);
            with(|e| {
                e.press = None;
                e.drop_on = None;
                e.dirty = true;
            });
        }
        Some(After::Menu(at, on_item)) => {
            view::context_menu(at, on_item);
            with(|e| {
                match e.after.take() {
                    Some(After::Launch(p)) => crate::apps::launch(&p.to_string_lossy()),
                    other => e.after = other,
                }
                out.append(&mut e.out);
            });
        }
        None => {}
    }
    (r, out)
}

// ---------- arrastar para cá ----------

fn drag_over(files: &[PathBuf], keys: u32, x: i32, y: i32, allowed: DROPEFFECT) -> DROPEFFECT {
    let mut r = DROPEFFECT_NONE;
    with(|e| {
        let (px, py) = ((x - e.win.rect.left) as f32, (y - e.win.rect.top) as f32);
        e.auto_scroll(py);
        let before = e.drop_on.as_ref().map(|d| d.1);
        e.drop_on = e.drop_place(px, py);
        if e.over_trash() {
            r = if allowed.0 & DROPEFFECT_MOVE.0 != 0 && !files.is_empty() { DROPEFFECT_MOVE } else { DROPEFFECT_NONE };
        } else if let Some(to) = e.drop_on.as_ref().and_then(|d| d.0.dir()) {
            r = drop_effect(files, to, keys, allowed);
        }
        if r == DROPEFFECT_NONE {
            e.drop_on = None;
        }
        if before != e.drop_on.as_ref().map(|d| d.1) {
            e.dirty = true;
        }
    });
    r
}

/// Mesmo disco move, outro disco copia; Ctrl força copiar e Shift força mover (como no Windows).
fn drop_effect(files: &[PathBuf], to: &Path, keys: u32, allowed: DROPEFFECT) -> DROPEFFECT {
    const SHIFT: u32 = 4;
    const CTRL: u32 = 8;
    // Pasta dentro dela mesma não existe.
    if files.is_empty() || files.iter().any(|f| inside(to, f)) {
        return DROPEFFECT_NONE;
    }
    let drive = |p: &Path| p.components().next().map(|c| c.as_os_str().to_ascii_uppercase());
    let copy = keys & CTRL != 0 || (keys & SHIFT == 0 && files.iter().any(|f| drive(f) != drive(to)));
    if copy {
        return if allowed.0 & DROPEFFECT_COPY.0 != 0 { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    }
    if files.iter().all(|f| f.parent().is_some_and(|d| work::same_path(d, to))) {
        return DROPEFFECT_NONE;
    }
    // Quem arrasta só deixa copiar (anexo de um programa): copia.
    if allowed.0 & DROPEFFECT_MOVE.0 != 0 { DROPEFFECT_MOVE } else { allowed & DROPEFFECT_COPY }
}

fn drag_leave() {
    with(|e| {
        e.drop_on = None;
        e.dirty = true;
    });
}

fn dropped(files: Vec<PathBuf>, how: DROPEFFECT) {
    with(|e| {
        e.dirty = true;
        if e.over_trash() {
            e.drop_on = None;
            work::start(Op::Recycle(files));
            return;
        }
        let Some((Place::Dir(to), _)) = e.drop_on.take() else { return };
        if how == DROPEFFECT_COPY {
            work::start(Op::Copy(files, to));
        } else if how == DROPEFFECT_MOVE {
            work::start(Op::Move(files, to));
        }
    });
}

// ---------- navegação e lista ----------

impl Explorer {
    fn s(&self) -> f32 {
        self.win.scale
    }

    fn place(&self) -> &Place {
        &self.tabs[self.tab].place
    }

    fn dir(&self) -> Option<&Path> {
        self.place().dir()
    }

    /// Arrastando por cima da lixeira da lateral?
    fn over_trash(&self) -> bool {
        matches!(self.drop_on, Some((_, Hit::Side(i))) if self.side.get(i).is_some_and(|s| s.trash))
    }

    fn build_side(&mut self) {
        let tr = |t: &str| vitral_core::i18n::tr(t).into_owned();
        let mut v = vec![Side { name: tr("Este computador"), glyph: "\u{E7F4}", place: Place::Home, trash: false, section: None }];
        for (n, g, p) in work::main_folders() {
            v.push(Side { name: tr(n), glyph: g, place: Place::Dir(p), trash: false, section: None });
        }
        for (i, p) in crate::filetools::favorites().into_iter().enumerate() {
            let place = Place::Dir(p);
            v.push(Side { name: place.title(), glyph: "\u{E735}", place, trash: false, section: (i == 0).then_some("Favoritas") });
        }
        v.push(Side { name: tr("Lixeira"), glyph: "\u{E74D}", place: Place::Home, trash: true, section: None });
        self.side = v;
    }

    /// Lê a pasta da aba. `fresh`: mudou de lugar (volta ao começo); senão, atualiza no lugar.
    fn load(&mut self, fresh: bool) {
        self.generation = work::next_generation();
        if fresh {
            self.cancel_edits();
            self.entries.clear();
            self.shown.clear();
            self.sel.clear();
            // Imagem que falhou antes ganha outra chance.
            self.pics.retain(|_, p| p.bmp.is_some());
            self.focus = None;
            self.anchor = 0;
            self.scroll = 0.0;
            self.target = 0.0;
            self.filter.set("");
            self.filtering = false;
            self.error = None;
            self.entered = Instant::now();
            self.loading = Some(Instant::now());
            self.rewatch();
            let title = windows_core::HSTRING::from(self.place().title());
            unsafe {
                let _ = SetWindowTextW(self.win.hwnd, &title);
                // Só mostra "Carregando" se a pasta demorar.
                SetTimer(Some(self.win.hwnd), TIMER_LOADING, 250, None);
            }
            self.out.push(Out::Changed);
        }
        self.deep = false;
        work::list(self.place().clone(), self.generation);
        self.dirty = true;
    }

    fn rewatch(&mut self) {
        if let Some(id) = self.watch.take() {
            work::unwatch(id);
        }
        self.watch_ticket = self.generation;
        if let Some(d) = self.dir() {
            work::watch(self.win.hwnd, d.to_path_buf(), self.watch_ticket);
        }
    }

    fn go(&mut self, to: Place) {
        if *self.place() == to {
            return self.load(false);
        }
        // Subindo uma pasta: a de onde veio fica escolhida.
        if let (Some(from), Some(dest)) = (self.dir().map(Path::to_path_buf), to.dir()) {
            if from.parent() == Some(dest) {
                self.want_select = vec![Place::Dir(from).title()];
            }
        }
        let deeper = to.dir().is_some_and(|d| self.dir().is_none_or(|now| d.starts_with(now)));
        self.enter_dir = if deeper { 1.0 } else { -1.0 };
        let t = &mut self.tabs[self.tab];
        let old = std::mem::replace(&mut t.place, to);
        t.back.push(old);
        t.forward.clear();
        self.load(true);
    }

    fn history(&mut self, back: bool) {
        let t = &mut self.tabs[self.tab];
        let (from, to) = if back { (&mut t.back, &mut t.forward) } else { (&mut t.forward, &mut t.back) };
        let Some(p) = from.pop() else { return };
        to.push(std::mem::replace(&mut t.place, p));
        self.enter_dir = if back { -1.0 } else { 1.0 };
        self.load(true);
    }

    fn up(&mut self) {
        let to = match self.dir() {
            None => return,
            Some(d) => d.parent().map_or(Place::Home, |p| Place::Dir(p.to_path_buf())),
        };
        self.go(to);
    }

    fn add_tab(&mut self, place: Place) {
        if self.tabs.len() >= MAX_TABS {
            return self.go(place);
        }
        self.tabs.insert(self.tab + 1, Tab::new(place));
        self.switch_tab(self.tab + 1);
    }

    fn switch_tab(&mut self, i: usize) {
        if i < self.tabs.len() && i != self.tab {
            self.enter_dir = if i > self.tab { 1.0 } else { -1.0 };
            self.tab = i;
            self.load(true);
        }
    }

    fn close_tab(&mut self, i: usize) {
        if self.tabs.len() == 1 {
            self.after = Some(After::Close);
            return;
        }
        self.tabs.remove(i);
        if i < self.tab {
            self.tab -= 1;
        } else if i == self.tab {
            self.tab = self.tab.min(self.tabs.len() - 1);
            self.load(true);
        }
        self.dirty = true;
    }

    /// Reaplica ordem e filtro, mantendo o que estava escolhido (pelo caminho).
    fn arrange(&mut self, keep: Vec<PathBuf>, focus: Option<PathBuf>) {
        let base = self.dir().map(Path::to_path_buf);
        // A página inicial tem ordem própria: pastas principais e depois os discos.
        if base.is_some() {
            model::sort(&mut self.entries, self.by, self.desc);
        }
        let text = if self.deep { "" } else { self.filter.text.trim() };
        self.shown = model::visible(&self.entries, text, self.hidden);
        self.sel.clear();
        self.focus = None;
        if !keep.is_empty() || focus.is_some() {
            let keep: HashSet<PathBuf> = keep.into_iter().collect();
            for (pos, i) in self.shown.iter().enumerate() {
                let p = self.entries[*i as usize].full(base.as_deref());
                if keep.contains(&p) {
                    self.sel.insert(*i);
                }
                if focus.as_ref() == Some(&p) {
                    self.focus = Some(pos);
                }
            }
        }
        self.anchor = self.focus.unwrap_or(0);
        self.set_target(self.target);
        self.dirty = true;
    }

    fn rearrange(&mut self) {
        let focus = self.focus.map(|f| self.path_at(f));
        self.arrange(self.selected(), focus);
    }

    fn receive(&mut self) {
        for (ticket, id) in work::take_watches() {
            if ticket == self.watch_ticket && self.watch.is_none() {
                self.watch = Some(id);
            } else {
                work::unwatch(id);
            }
        }
        // Demorou e a pessoa já foi para outro lugar: não a tira de lá.
        if let Some((p, file, _)) = work::take_typed().filter(|t| t.2 == self.watch_ticket) {
            if file {
                self.after = Some(After::Launch(p));
            } else {
                self.go(Place::Dir(p));
            }
        }
        for l in work::take_listings() {
            if l.generation != self.generation {
                continue;
            }
            let (keep, focus) = (self.selected(), self.focus.map(|f| self.path_at(f)));
            let at = self.focus;
            if l.done {
                self.loading = None;
            }
            if l.append {
                if l.entries.is_empty() {
                    self.dirty = true;
                    continue;
                }
                self.entries.extend(l.entries);
            } else {
                self.entries = l.entries;
                self.error = l.error;
            }
            // Um nome sendo digitado continua no mesmo arquivo.
            let editing = self.rename.take().map(|(i, t)| (keep.first().cloned(), i, t));
            self.arrange(keep, focus);
            // O item do teclado foi apagado ou movido: continua no vizinho, não no começo da lista.
            if let (Some(at), None, Some(last)) = (at, self.focus, self.shown.len().checked_sub(1)) {
                self.focus = Some(at.min(last));
                self.anchor = at.min(last);
            }
            if let Some((Some(p), _, t)) = editing {
                let base = self.dir().map(Path::to_path_buf);
                if let Some(i) = self.shown.iter().find(|i| self.entries[**i as usize].full(base.as_deref()) == p) {
                    self.rename = Some((*i, t));
                }
            }
            if !self.want_select.is_empty() {
                self.pick_wanted();
            }
        }
        for p in work::take_pics() {
            if let Some((ext, kind)) = p.kind {
                self.kinds.insert(ext, kind);
            }
            self.dirty = true;
            view::store_pic(self, p.key, p.px, p.image);
        }
        for d in work::take_done() {
            if d.forget {
                self.undo.clear();
            }
            if !d.undo.is_empty() {
                self.undo.push(d.undo);
                if self.undo.len() > 20 {
                    self.undo.remove(0);
                }
            }
            if d.failed {
                self.out.push(Out::Notice("Nem tudo foi feito", vitral_core::i18n::tr("O Windows recusou ou não achou algum dos arquivos.").into_owned()));
            }
            self.want_select = d.select;
            self.load(false);
        }
    }

    fn pick_wanted(&mut self) {
        let want: HashSet<String> = self.want_select.iter().cloned().collect();
        let got: Vec<usize> = (0..self.shown.len()).filter(|p| want.contains(&self.entries[self.shown[*p] as usize].name)).collect();
        let Some(first) = got.first().copied() else {
            self.want_select.clear();
            return;
        };
        self.want_select.clear();
        self.sel = got.iter().map(|p| self.shown[*p]).collect();
        self.focus = Some(first);
        self.anchor = first;
        self.reveal(first);
        if std::mem::take(&mut self.want_rename) {
            self.start_rename();
        }
    }

    fn entry(&self, pos: usize) -> Option<&Entry> {
        self.shown.get(pos).map(|i| &self.entries[*i as usize])
    }

    fn path_at(&self, pos: usize) -> PathBuf {
        self.entry(pos).map(|e| e.full(self.dir())).unwrap_or_default()
    }

    fn selected(&self) -> Vec<PathBuf> {
        self.shown.iter().filter(|i| self.sel.contains(i)).map(|i| self.entries[*i as usize].full(self.dir())).collect()
    }

    /// A página inicial mostra lugares, não arquivos: nada de renomear ou apagar ali.
    fn editable(&self) -> bool {
        self.dir().is_some()
    }

    // ---------- geometria (pixels da janela) ----------

    fn layout(&self) -> Layout {
        match (self.place(), self.grid) {
            (Place::Home, _) => Layout::Tiles,
            (_, true) => Layout::Grid,
            _ => Layout::Details,
        }
    }

    /// A área que rola.
    fn area(&self) -> D2D_RECT_F {
        let s = self.s();
        let (w, h) = self.win.size_px();
        let head = if self.layout() == Layout::Details { HEAD_H } else { 0.0 };
        D2D_RECT_F { left: SIDE_W * s, top: (TABS_H + TOOLS_H + head) * s, right: w, bottom: h - STATUS_H * s }
    }

    /// (colunas, largura, altura) de cada item.
    fn cell(&self) -> (usize, f32, f32) {
        let s = self.s();
        let a = self.area();
        let w = a.right - a.left - 24.0 * s;
        match self.layout() {
            Layout::Details => (1, w, ROW_H * s),
            l => {
                let (cw, ch) = if l == Layout::Grid { (118.0 * s, 124.0 * s) } else { (236.0 * s, 74.0 * s) };
                let cols = ((w / cw) as usize).max(1);
                (cols, w / cols as f32, ch)
            }
        }
    }

    fn item_rect(&self, pos: usize) -> D2D_RECT_F {
        let a = self.area();
        let (cols, w, h) = self.cell();
        let x = a.left + 10.0 * self.s() + (pos % cols) as f32 * w;
        let y = a.top + 4.0 * self.s() + (pos / cols) as f32 * h - self.scroll;
        crate::draw::rect(x, y, w, h)
    }

    fn content_h(&self) -> f32 {
        let (cols, _, h) = self.cell();
        self.shown.len().div_ceil(cols) as f32 * h + 16.0 * self.s()
    }

    fn max_scroll(&self) -> f32 {
        let a = self.area();
        (self.content_h() - (a.bottom - a.top)).max(0.0)
    }

    fn set_target(&mut self, v: f32) {
        self.target = v.clamp(0.0, self.max_scroll());
        if crate::appearance::reduced_motion() || (self.target - self.scroll).abs() > 6000.0 * self.s() {
            self.scroll = self.target;
        }
        self.dirty = true;
    }

    /// Posições à vista agora.
    fn visible_range(&self) -> std::ops::Range<usize> {
        let a = self.area();
        let (cols, _, h) = self.cell();
        let first = ((self.scroll - 4.0 * self.s()) / h).max(0.0) as usize * cols;
        let rows = ((a.bottom - a.top) / h) as usize + 2;
        first.min(self.shown.len())..(first + rows * cols).min(self.shown.len())
    }

    fn reveal(&mut self, pos: usize) {
        let a = self.area();
        let (cols, _, h) = self.cell();
        let y = 4.0 * self.s() + (pos / cols) as f32 * h;
        let view = a.bottom - a.top;
        if y < self.target {
            self.set_target(y - 4.0 * self.s());
        } else if y + h > self.target + view {
            self.set_target(y + h - view + 8.0 * self.s());
        }
    }

    fn item_at(&self, x: f32, y: f32) -> Option<usize> {
        let a = self.area();
        if !crate::draw::hit(&a, x, y) {
            return None;
        }
        self.visible_range().find(|p| crate::draw::hit(&self.item_rect(*p), x, y))
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if let Some((h, _)) = self.hits.iter().rev().find(|(_, r)| crate::draw::hit(r, x, y)) {
            return Some(*h);
        }
        if let Some(i) = self.item_at(x, y) {
            return Some(Hit::Item(i));
        }
        if crate::draw::hit(&self.area(), x, y) {
            return Some(Hit::List);
        }
        (y < TABS_H * self.s()).then_some(Hit::Caption)
    }

    /// Borda de redimensionar embaixo do mouse: (-1/0/1 na horizontal, na vertical).
    fn edge(&self, x: f32, y: f32) -> Option<(i32, i32)> {
        if self.restore.is_some() {
            return None;
        }
        let (w, h) = self.win.size_px();
        let e = EDGE * self.s();
        let side = |v: f32, max: f32| if v < e { -1 } else if v >= max - e { 1 } else { 0 };
        let r = (side(x, w), side(y, h));
        (r != (0, 0)).then_some(r)
    }

    fn drop_place(&self, x: f32, y: f32) -> Option<(Place, Hit)> {
        match self.hit(x, y) {
            Some(Hit::Item(i)) if self.entry(i).is_some_and(|e| e.dir) => Some((Place::Dir(self.path_at(i)), Hit::Item(i))),
            Some(Hit::Item(_) | Hit::List) if !self.deep => self.dir().map(|d| (Place::Dir(d.to_path_buf()), Hit::List)),
            Some(h @ Hit::Side(i)) => Some((self.side.get(i)?.place.clone(), h)),
            Some(h @ Hit::Tab(i)) => Some((self.tabs.get(i)?.place.clone(), h)),
            Some(h @ Hit::Crumb(i)) => Some((Place::Dir(model::crumbs(self.dir()?).get(i)?.1.clone()), h)),
            _ => None,
        }
    }

    fn auto_scroll(&mut self, y: f32) {
        let a = self.area();
        let z = 28.0 * self.s();
        if y > a.top && y < a.top + z {
            self.set_target(self.target - 14.0 * self.s());
        } else if y < a.bottom && y > a.bottom - z {
            self.set_target(self.target + 14.0 * self.s());
        }
    }

    // ---------- ações ----------

    fn open_item(&mut self, pos: usize, new_tab: bool) {
        let Some(e) = self.entry(pos) else { return };
        let (dir, link) = (e.dir, e.ext() == "lnk");
        let p = self.path_at(pos);
        // Atalho para uma pasta também abre aqui.
        let to = if dir { Some(p.clone()) } else { link.then(|| crate::apps::link_target(&p).map(PathBuf::from)).flatten().filter(|t| t.is_dir()) };
        match to {
            Some(d) if new_tab => self.add_tab(Place::Dir(d)),
            Some(d) => self.go(Place::Dir(d)),
            None => self.after = Some(After::Launch(p)),
        }
    }

    fn select_only(&mut self, pos: usize) {
        self.sel = self.shown.get(pos).copied().into_iter().collect();
        self.focus = Some(pos);
        self.anchor = pos;
        self.dirty = true;
    }

    fn select_range(&mut self, pos: usize, add: bool) {
        if !add {
            self.sel.clear();
        }
        let (a, b) = (self.anchor.min(pos), self.anchor.max(pos));
        for i in &self.shown[a.min(self.shown.len())..(b + 1).min(self.shown.len())] {
            self.sel.insert(*i);
        }
        self.focus = Some(pos);
        self.dirty = true;
    }

    fn start_rename(&mut self) {
        let Some(pos) = self.focus.filter(|_| self.editable()) else { return };
        let Some(e) = self.entry(pos) else { return };
        let mut t = TextEdit::new("", false);
        t.max_len = 250;
        t.set(&e.name);
        // Deixa a extensão de fora da seleção.
        let end = if e.dir { e.name.len() } else { e.name.rfind('.').filter(|i| *i > 0).unwrap_or(e.name.len()) };
        t.select(0, end);
        self.select_only(pos);
        self.rename = Some((self.shown[pos], t));
        self.reveal(pos);
    }

    fn commit_rename(&mut self) {
        let Some((i, t)) = self.rename.take() else { return };
        self.dirty = true;
        let Some(e) = self.entries.get(i as usize) else { return };
        let new = t.text.trim().to_string();
        if new == e.name || new.is_empty() {
            return;
        }
        if !model::valid_name(&new) {
            self.out.push(Out::Notice("Nome não permitido", vitral_core::i18n::tr("O Windows não aceita \\ / : * ? \" < > | nem ponto no fim.").into_owned()));
            return;
        }
        work::start(Op::Rename(e.full(self.dir()), new));
    }

    fn cancel_edits(&mut self) {
        self.rename = None;
        self.path_edit = None;
        self.dirty = true;
    }

    fn new_folder(&mut self) {
        let Some(d) = self.dir().map(Path::to_path_buf) else { return };
        match work::new_folder(&d) {
            Ok(n) => {
                // Criar pasta não se desfaz: Ctrl+Z não pode voltar outra coisa no lugar.
                self.undo.clear();
                self.filter.set("");
                self.want_select = vec![n];
                self.want_rename = true;
                self.load(false);
            }
            Err(e) => {
                log::warn!("explorador: não criou a pasta ({e})");
                self.out.push(Out::Notice("Não deu para criar a pasta", vitral_core::i18n::tr("O Windows negou o acesso ou o pedido foi cancelado.").into_owned()));
            }
        }
    }

    fn copy(&mut self, cut: bool) {
        let files = self.selected();
        if files.is_empty() || (cut && !self.editable()) {
            return;
        }
        if work::copy_files(self.win.hwnd, &files, cut) {
            self.cut = if cut { files } else { Vec::new() };
            self.dirty = true;
        } else {
            // Sem aviso, o próximo "colar" traria o que estava copiado antes.
            self.out.push(Out::Notice("Não deu para copiar", String::new()));
        }
    }

    fn paste(&mut self) {
        let Some(to) = self.dir().map(Path::to_path_buf) else { return };
        let (files, cut) = work::clipboard_files(self.win.hwnd);
        // Uma pasta não cabe dentro dela mesma.
        if files.is_empty() || files.iter().any(|f| inside(&to, f)) {
            return;
        }
        self.cut.clear();
        if cut {
            // Os que já estão aqui ficam como estão.
            let files: Vec<PathBuf> = files.into_iter().filter(|f| !f.parent().is_some_and(|d| work::same_path(d, &to))).collect();
            if files.is_empty() {
                return;
            }
            work::clear_clipboard(self.win.hwnd);
            work::start(Op::Move(files, to));
        } else {
            work::start(Op::Copy(files, to));
        }
    }

    fn delete(&mut self, forever: bool) {
        let files = self.selected();
        if !files.is_empty() && self.editable() {
            work::start(if forever { Op::Delete(files) } else { Op::Recycle(files) });
        }
    }

    fn undo_last(&mut self) {
        if let Some(u) = self.undo.pop() {
            work::undo(u);
        }
    }

    fn edit_path(&mut self) {
        let mut t = TextEdit::new("", false);
        t.max_len = 32_000;
        t.set(&self.dir().map(|d| d.display().to_string()).unwrap_or_default());
        t.select(0, t.text.len());
        self.path_edit = Some(t);
        self.filtering = false;
        self.dirty = true;
    }

    fn commit_path(&mut self) {
        let Some(t) = self.path_edit.take() else { return };
        self.dirty = true;
        let text = expand_vars(t.text.trim().trim_matches('"'));
        if text.is_empty() {
            return self.go(Place::Home);
        }
        // "D:" sozinho quer dizer a raiz do disco.
        let p = PathBuf::from(if text.len() == 2 && text.ends_with(':') { format!("{text}\\") } else { text });
        // A resposta chega em `receive`: abre o arquivo ou entra na pasta.
        work::check_typed(p, self.watch_ticket);
    }

    fn deep_search(&mut self) {
        let text = self.filter.text.trim().to_string();
        let Some(d) = self.dir().map(Path::to_path_buf) else { return };
        if text.is_empty() {
            return;
        }
        self.generation = work::next_generation();
        self.entries.clear();
        self.deep = true;
        self.loading = Some(Instant::now());
        self.arrange(Vec::new(), None);
        self.set_target(0.0);
        work::search(d, text, self.hidden, self.generation);
    }

    fn filter_changed(&mut self) {
        if self.deep {
            return self.load(false);
        }
        self.arrange(Vec::new(), None);
        self.set_target(0.0);
    }

    fn sort_by(&mut self, by: By) {
        if self.by == by {
            self.desc = !self.desc;
        } else {
            self.by = by;
            // Data e tamanho: o mais útil primeiro é o mais novo e o maior.
            self.desc = matches!(by, By::Date | By::Size);
        }
        self.rearrange();
        self.save();
    }

    fn save(&mut self) {
        let r = self.restore.unwrap_or(self.win.rect);
        let s = self.s();
        let yes = |b: bool| if b { "sim" } else { "nao" }.to_string();
        self.out.push(Out::Save(vec![
            ("explorador_grade", yes(self.grid)),
            ("explorador_ordem", self.by.key().into()),
            ("explorador_inverso", yes(self.desc)),
            ("explorador_ocultos", yes(self.hidden)),
            ("explorador_tamanho", format!("{:.0},{:.0}", (r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)),
        ]));
    }

    fn shut(&mut self) {
        work::next_generation();
        work::set_window(HWND::default());
        work::want(Vec::new());
        work::take_typed();
        for id in self.watch.take().into_iter().chain(work::take_watches().into_iter().map(|w| w.1)) {
            work::unwatch(id);
        }
        drop::revoke(self.win.hwnd);
        unsafe {
            let _ = KillTimer(Some(self.win.hwnd), TIMER_REFRESH);
            let _ = KillTimer(Some(self.win.hwnd), TIMER_LOADING);
        }
    }

    // ---------- janela ----------

    fn work_area(&self) -> RECT {
        crate::sys::monitor_info(unsafe { MonitorFromWindow(self.win.hwnd, MONITOR_DEFAULTTONEAREST) }).rcWork
    }

    fn place_win(&mut self, gpu: Option<&Gpu>, r: RECT) {
        if let Some(g) = gpu {
            if let Err(e) = self.win.move_to(g, r) {
                log::warn!("explorador: não mudou de tamanho ({e})");
            }
        }
        self.set_target(self.target);
        self.scroll = self.scroll.min(self.max_scroll());
        self.dirty = true;
    }

    fn toggle_max(&mut self, gpu: Option<&Gpu>) {
        match self.restore.take() {
            Some(r) => {
                self.win.params.corner_radius = 12.0;
                self.place_win(gpu, r);
            }
            None => {
                let area = self.work_area();
                self.restore = Some(self.win.rect);
                self.win.params.corner_radius = 0.0;
                self.place_win(gpu, area);
            }
        }
    }

    /// Soltou a janela num monitor com outra escala: refaz as fontes e o tamanho.
    fn settle_scale(&mut self, gpu: Option<&Gpu>) {
        let s = crate::sys::monitor_scale(unsafe { MonitorFromWindow(self.win.hwnd, MONITOR_DEFAULTTONEAREST) });
        let old = self.s();
        let Some(g) = gpu.filter(|_| (s - old).abs() > 0.001) else { return };
        if self.win.set_scale(g, s).is_err() {
            return;
        }
        self.layouts.clear();
        let mut r = self.win.rect;
        r.right = r.left + ((r.right - r.left) as f32 * s / old) as i32;
        r.bottom = r.top + ((r.bottom - r.top) as f32 * s / old) as i32;
        self.place_win(gpu, r);
    }

    fn press_button(&mut self, h: Hit, gpu: Option<&Gpu>) {
        match h {
            Hit::Close => self.after = Some(After::Close),
            Hit::Max => self.toggle_max(gpu),
            Hit::Min => {
                unsafe {
                    let _ = ShowWindow(self.win.hwnd, SW_MINIMIZE);
                }
                self.out.push(Out::Changed);
            }
            Hit::Tab(i) => self.switch_tab(i),
            Hit::TabClose(i) => self.close_tab(i),
            Hit::NewTab => self.add_tab(Place::Home),
            Hit::Back => self.history(true),
            Hit::Forward => self.history(false),
            Hit::Up => self.up(),
            Hit::Refresh => self.load(false),
            Hit::Crumb(i) => {
                if let Some((_, p)) = self.dir().and_then(|d| model::crumbs(d).into_iter().nth(i)) {
                    self.go(Place::Dir(p));
                }
            }
            Hit::PathBox => self.edit_path(),
            Hit::AsList | Hit::AsGrid => {
                self.grid = h == Hit::AsGrid;
                self.entered = Instant::now();
                self.enter_dir = 0.0;
                self.set_target(0.0);
                if let Some(f) = self.focus {
                    self.reveal(f);
                }
                self.scroll = self.target;
                self.save();
            }
            Hit::Side(i) if self.side.get(i).is_some_and(|s| s.trash) => crate::shellitems::open_trash(),
            Hit::Side(i) => {
                if let Some(p) = self.side.get(i).map(|s| s.place.clone()) {
                    self.go(p);
                }
            }
            Hit::Header(b) => self.sort_by(b),
            _ => {}
        }
        self.dirty = true;
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, gpu: Option<&Gpu>) -> Option<LRESULT> {
        let (x, y) = ((lp.0 & 0xffff) as i16 as f32, ((lp.0 >> 16) & 0xffff) as i16 as f32);
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let done = Some(LRESULT(0));
        match msg {
            WM_APP_EXPLORER => {
                self.receive();
                done
            }
            WM_APP_FOLDER => {
                // Avisos em rajada (extraindo um ZIP…) viram uma leitura só.
                unsafe {
                    SetTimer(Some(self.win.hwnd), TIMER_REFRESH, 180, None);
                }
                done
            }
            WM_TIMER => {
                unsafe {
                    let _ = KillTimer(Some(self.win.hwnd), wp.0);
                }
                match wp.0 {
                    TIMER_REFRESH if !self.deep => self.load(false),
                    _ => self.dirty = true,
                }
                done
            }
            WM_DEVICECHANGE => {
                if self.dir().is_none() {
                    self.load(false);
                }
                None
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xffff) as u32 != WA_INACTIVE && !work::can_paste() {
                    self.cut.clear();
                }
                self.dirty = true;
                None
            }
            WM_SIZE => {
                self.dirty = true;
                self.out.push(Out::Changed);
                None
            }
            // O Windows mudou a janela por conta própria (monitor desligado, outra escala).
            WM_WINDOWPOSCHANGED | WM_DPICHANGED => {
                let mut r = RECT::default();
                unsafe {
                    let ok = GetWindowRect(self.win.hwnd, &mut r).is_ok() && !IsIconic(self.win.hwnd).as_bool();
                    if ok && r != self.win.rect {
                        self.place_win(gpu, r);
                    }
                }
                if self.press.is_none() {
                    self.settle_scale(gpu);
                }
                (msg == WM_DPICHANGED).then_some(LRESULT(0))
            }
            WM_CLOSE => {
                self.after = Some(After::Close);
                done
            }
            WM_MOUSEWHEEL => {
                let d = (wp.0 >> 16) as i16 as f32 / 120.0;
                let (mx, _) = self.mouse.unwrap_or((f32::MAX, 0.0));
                if mx < SIDE_W * self.s() {
                    self.side_scroll = (self.side_scroll - d * 60.0).max(0.0);
                    self.dirty = true;
                } else {
                    let (_, _, h) = self.cell();
                    self.set_target(self.target - d * (h * 3.0).clamp(96.0 * self.s(), 200.0 * self.s()));
                }
                done
            }
            WM_MOUSELEAVE => {
                self.tracking = false;
                self.mouse = None;
                self.hover = None;
                self.dirty = true;
                done
            }
            WM_MOUSEMOVE => {
                self.mouse_move(x, y, gpu);
                done
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                self.mouse_down(x, y, ctrl, shift, gpu);
                done
            }
            WM_LBUTTONUP => {
                let p = self.press.take();
                self.band = None;
                self.dirty = true;
                match p {
                    Some(Press::Button(h)) if self.hit(x, y) == Some(h) => self.press_button(h, gpu),
                    Some(Press::Item { index, single: true, .. }) => self.select_only(index),
                    Some(Press::Move { .. }) => {
                        self.settle_scale(gpu);
                        let mut c = POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut c);
                        }
                        // Soltou no alto da tela: enche a tela.
                        if self.restore.is_none() && c.y <= self.work_area().top + 2 {
                            self.toggle_max(gpu);
                        }
                    }
                    Some(Press::Resize { .. }) => self.save(),
                    _ => {}
                }
                unsafe {
                    if GetCapture() == self.win.hwnd {
                        // O aviso de volta chega com a janela emprestada e é ignorado: já soltamos.
                        let _ = ReleaseCapture();
                    }
                }
                done
            }
            WM_CAPTURECHANGED => {
                self.press = None;
                self.band = None;
                self.dirty = true;
                done
            }
            WM_RBUTTONDOWN => {
                self.commit_edits();
                match self.hit(x, y) {
                    Some(Hit::Item(i)) if !self.sel.contains(&self.shown[i]) => self.select_only(i),
                    Some(Hit::List) => self.sel.clear(),
                    _ => {}
                }
                self.dirty = true;
                done
            }
            WM_RBUTTONUP => {
                let at = POINT { x: self.win.rect.left + x as i32, y: self.win.rect.top + y as i32 };
                match self.hit(x, y) {
                    Some(Hit::Item(_)) => self.after = Some(After::Menu(at, true)),
                    Some(Hit::List) => self.after = Some(After::Menu(at, false)),
                    _ => {}
                }
                done
            }
            WM_MBUTTONUP => {
                match self.hit(x, y) {
                    Some(Hit::Tab(i) | Hit::TabClose(i)) => self.close_tab(i),
                    Some(Hit::Item(i)) if self.entry(i).is_some_and(|e| e.dir) => self.open_item(i, true),
                    Some(Hit::Side(i)) if !self.side[i].trash => {
                        let p = self.side[i].place.clone();
                        self.add_tab(p);
                    }
                    _ => {}
                }
                done
            }
            WM_XBUTTONUP => {
                self.history((wp.0 >> 16) & 0xffff == 1);
                Some(LRESULT(1))
            }
            WM_CHAR => {
                self.typed_char(wp.0 as u32);
                done
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let alt = msg == WM_SYSKEYDOWN;
                // Tecla segurada: cola, apaga, abre… uma vez só (nas caixas de texto e nas setas, repete).
                let held = lp.0 & (1 << 30) != 0;
                let typing = self.rename.is_some() || self.path_edit.is_some() || self.filtering;
                if held && !typing && once(wp.0 as u16, ctrl) {
                    return done;
                }
                self.key(wp.0 as u16, ctrl, shift, alt, gpu).then_some(LRESULT(0))
            }
            // Alt sozinho não abre o menu do sistema (roubaria o teclado).
            WM_SYSCOMMAND if wp.0 & 0xfff0 == SC_KEYMENU as usize => done,
            WM_SETCURSOR => {
                let mut c = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut c);
                }
                let (cx, cy) = ((c.x - self.win.rect.left) as f32, (c.y - self.win.rect.top) as f32);
                let id = match (self.edge(cx, cy), self.hit(cx, cy)) {
                    (Some((0, _)), _) => IDC_SIZENS,
                    (Some((_, 0)), _) => IDC_SIZEWE,
                    (Some((a, b)), _) if a == b => IDC_SIZENWSE,
                    (Some(_), _) => IDC_SIZENESW,
                    (_, Some(Hit::Search)) => IDC_IBEAM,
                    _ => IDC_ARROW,
                };
                unsafe {
                    if let Ok(c) = LoadCursorW(None, id) {
                        SetCursor(Some(c));
                    }
                }
                Some(LRESULT(1))
            }
            _ => None,
        }
    }

    fn commit_edits(&mut self) {
        self.commit_rename();
        self.path_edit = None;
    }

    fn mouse_down(&mut self, x: f32, y: f32, ctrl: bool, shift: bool, gpu: Option<&Gpu>) {
        self.keys = false;
        self.dirty = true;
        let s = self.s();
        let fmt = self.win.fonts.body.clone();
        if let Some((_, t)) = &mut self.rename {
            if t.click(x, y, shift, &self.dwrite, &fmt, s) {
                return;
            }
        }
        if let Some(t) = &mut self.path_edit {
            if t.click(x, y, shift, &self.dwrite, &fmt, s) {
                return;
            }
        }
        self.commit_edits();
        unsafe {
            SetCapture(self.win.hwnd);
        }
        let mut at = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut at);
        }
        if let Some(edge) = self.edge(x, y) {
            self.press = Some(Press::Resize { at, rect: self.win.rect, edge });
            return;
        }
        let Some(h) = self.hit(x, y) else { return };
        let double = self.last_click.is_some_and(|(b, t)| b == h && t.elapsed().as_millis() < unsafe { GetDoubleClickTime() } as u128);
        self.last_click = if double { None } else { Some((h, Instant::now())) };
        self.filtering = h == Hit::Search;
        match h {
            Hit::Search => {
                self.filter.click(x, y, shift, &self.dwrite, &fmt, s);
            }
            Hit::Caption if double => self.toggle_max(gpu),
            Hit::Caption => self.press = Some(Press::Move { at, rect: self.win.rect }),
            Hit::Item(i) if double && !ctrl && !shift => {
                self.select_only(i);
                self.open_item(i, false);
            }
            Hit::Item(i) => {
                let id = self.shown[i];
                let was = self.sel.contains(&id);
                if shift {
                    self.select_range(i, ctrl);
                } else if ctrl {
                    if was { self.sel.remove(&id) } else { self.sel.insert(id) };
                    self.focus = Some(i);
                    self.anchor = i;
                } else if !was {
                    self.select_only(i);
                } else {
                    self.focus = Some(i);
                    self.anchor = i;
                }
                self.press = Some(Press::Item { index: i, at: (x, y), single: was && !ctrl && !shift });
            }
            Hit::List => {
                if !ctrl {
                    self.sel.clear();
                }
                self.press = Some(Press::Band { from: (x, y + self.scroll), base: self.sel.clone() });
            }
            Hit::Bar => {
                let (_, thumb) = self.bar_rects();
                let inside = crate::draw::hit(&thumb, x, y);
                let grab = if inside { y - thumb.top } else { (thumb.bottom - thumb.top) * 0.5 };
                self.press = Some(Press::Bar { grab });
                self.mouse_move(x, y, gpu);
            }
            h => self.press = Some(Press::Button(h)),
        }
    }

    /// (trilho, pegador) da barra de rolagem.
    fn bar_rects(&self) -> (D2D_RECT_F, D2D_RECT_F) {
        let s = self.s();
        let a = self.area();
        let track = D2D_RECT_F { left: a.right - 14.0 * s, top: a.top + 4.0 * s, right: a.right - 2.0 * s, bottom: a.bottom - 4.0 * s };
        let (view, full) = (a.bottom - a.top, self.content_h().max(1.0));
        let h = (track.bottom - track.top) * (view / full).min(1.0);
        let h = h.max(28.0 * s).min(track.bottom - track.top);
        let k = if self.max_scroll() > 0.0 { self.scroll / self.max_scroll() } else { 0.0 };
        let top = track.top + (track.bottom - track.top - h) * k;
        (track, D2D_RECT_F { top, bottom: top + h, ..track })
    }

    fn mouse_move(&mut self, x: f32, y: f32, gpu: Option<&Gpu>) {
        if !self.tracking {
            let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.win.hwnd, dwHoverTime: 0 };
            self.tracking = unsafe { TrackMouseEvent(&mut t) }.is_ok();
        }
        self.mouse = Some((x, y));
        let mut c = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut c);
        }
        let s = self.s();
        match &self.press {
            Some(Press::Move { at, rect }) => {
                let (dx, dy) = (c.x - at.x, c.y - at.y);
                if self.restore.is_some() {
                    // Puxou a janela cheia para baixo: volta ao tamanho dela embaixo do mouse.
                    if dy.abs() > 6 {
                        let old = self.restore.unwrap_or(self.win.rect);
                        let k = (c.x - self.win.rect.left) as f32 / (self.win.rect.right - self.win.rect.left).max(1) as f32;
                        self.toggle_max(gpu);
                        let w = old.right - old.left;
                        let left = c.x - (w as f32 * k) as i32;
                        let r = RECT { left, top: self.work_area().top, right: left + w, bottom: self.work_area().top + old.bottom - old.top };
                        self.press = Some(Press::Move { at: c, rect: r });
                        self.place_win(gpu, r);
                    }
                    return;
                }
                let r = RECT { left: rect.left + dx, top: rect.top + dy, right: rect.right + dx, bottom: rect.bottom + dy };
                self.place_win(gpu, r);
            }
            Some(Press::Resize { at, rect, edge }) => {
                let (dx, dy) = (c.x - at.x, c.y - at.y);
                let (mw, mh) = ((MIN_W * s) as i32, (MIN_H * s) as i32);
                let mut r = *rect;
                match edge.0 {
                    -1 => r.left = (r.left + dx).min(r.right - mw),
                    1 => r.right = (r.right + dx).max(r.left + mw),
                    _ => {}
                }
                match edge.1 {
                    -1 => r.top = (r.top + dy).min(r.bottom - mh),
                    1 => r.bottom = (r.bottom + dy).max(r.top + mh),
                    _ => {}
                }
                self.place_win(gpu, r);
            }
            Some(Press::Item { at, .. }) => {
                if (x - at.0).abs().max((y - at.1).abs()) > 5.0 * s {
                    self.press = None;
                    let files = self.selected();
                    if !files.is_empty() {
                        self.after = Some(After::Drag(files));
                    }
                }
            }
            Some(Press::Band { from, base }) => {
                let from = *from;
                let mut sel = base.clone();
                self.auto_scroll(y);
                let (y0, y1) = (from.1 - self.scroll, y);
                let band = D2D_RECT_F { left: from.0.min(x), top: y0.min(y1), right: from.0.max(x), bottom: y0.max(y1) };
                // Só as linhas tocadas (a lista pode ter milhares).
                let a = self.area();
                let (cols, _, h) = self.cell();
                let row = |v: f32| ((v - a.top - 4.0 * s + self.scroll) / h).max(0.0) as usize;
                let range = row(band.top) * cols..((row(band.bottom) + 1) * cols).min(self.shown.len());
                for p in range {
                    let r = self.item_rect(p);
                    if r.left < band.right && r.right > band.left && r.top < band.bottom && r.bottom > band.top {
                        sel.insert(self.shown[p]);
                        self.focus = Some(p);
                    }
                }
                self.sel = sel;
                self.band = Some(band);
                self.dirty = true;
            }
            Some(Press::Bar { grab }) => {
                let (track, thumb) = self.bar_rects();
                let room = (track.bottom - track.top) - (thumb.bottom - thumb.top);
                let k = if room > 0.0 { (y - grab - track.top) / room } else { 0.0 };
                self.target = (k * self.max_scroll()).clamp(0.0, self.max_scroll());
                self.scroll = self.target;
                self.dirty = true;
            }
            _ => {}
        }
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
    }

    fn typed_char(&mut self, code: u32) {
        let Some(ch) = char::from_u32(code).filter(|c| !c.is_control()) else { return };
        self.dirty = true;
        if let Some((_, t)) = &mut self.rename {
            t.char(ch);
        } else if let Some(t) = &mut self.path_edit {
            t.char(ch);
        } else if self.filtering {
            self.filter.char(ch);
            self.filter_changed();
        } else if ch != ' ' || !self.typed.0.is_empty() {
            // Digitar vai para o primeiro nome que começa assim.
            let now = Instant::now();
            if self.typed.1.is_none_or(|t| now.duration_since(t) > Duration::from_millis(900)) {
                self.typed.0.clear();
            }
            self.typed.0.extend(ch.to_lowercase());
            self.typed.1 = Some(now);
            let text = self.typed.0.clone();
            if let Some(p) = (0..self.shown.len()).find(|p| self.entry(*p).is_some_and(|e| e.name.to_lowercase().starts_with(&text))) {
                self.select_only(p);
                self.reveal(p);
            }
        }
    }

    fn key(&mut self, vk: u16, ctrl: bool, shift: bool, alt: bool, gpu: Option<&Gpu>) -> bool {
        self.dirty = true;
        let hwnd = self.win.hwnd;
        let esc = vk == VK_ESCAPE.0;
        // Caixas de texto primeiro.
        if let Some((_, t)) = &mut self.rename {
            if esc {
                self.rename = None;
            } else if t.key(vk, hwnd) == KeyResult::Enter {
                self.commit_rename();
            }
            return !alt;
        }
        if let Some(t) = &mut self.path_edit {
            if esc {
                self.path_edit = None;
            } else if t.key(vk, hwnd) == KeyResult::Enter {
                self.commit_path();
            }
            return !alt;
        }
        if self.filtering && !alt {
            if esc {
                self.filtering = false;
                self.filter.set("");
                self.filter_changed();
                return true;
            }
            if vk == VK_DOWN.0 {
                self.filtering = false;
                self.keys = true;
                if !self.shown.is_empty() {
                    self.select_only(0);
                }
                return true;
            }
            match self.filter.key(vk, hwnd) {
                KeyResult::Enter => self.deep_search(),
                KeyResult::Changed => self.filter_changed(),
                KeyResult::Ignored if ctrl => {}
                _ => return true,
            }
            if !ctrl {
                return true;
            }
        }
        let n = self.shown.len();
        if alt {
            match VIRTUAL_KEY(vk) {
                VK_LEFT => self.history(true),
                VK_RIGHT => self.history(false),
                VK_UP => self.up(),
                VK_RETURN => {
                    if let Some(p) = self.selected().first() {
                        view::properties(p);
                    }
                }
                _ => return false,
            }
            return true;
        }
        if ctrl {
            match vk as u8 {
                b'A' => self.sel = self.shown.iter().copied().collect(),
                b'C' => self.copy(false),
                b'X' => self.copy(true),
                b'V' => self.paste(),
                b'Z' => self.undo_last(),
                b'N' if shift => self.new_folder(),
                b'T' => self.add_tab(Place::Home),
                b'W' => self.close_tab(self.tab),
                b'L' => self.edit_path(),
                b'F' => self.filtering = true,
                b'H' => self.toggle_hidden(),
                b'\t' => {
                    let k = self.tabs.len();
                    self.switch_tab(if shift { (self.tab + k - 1) % k } else { (self.tab + 1) % k });
                }
                _ => {}
            }
            if !matches!(VIRTUAL_KEY(vk), VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END) {
                return true;
            }
        }
        let (cols, _, h) = self.cell();
        let page = (((self.area().bottom - self.area().top) / h) as usize).max(1) * cols;
        let now = self.focus;
        let step = |d: isize| now.map_or(0, |f| (f as isize + d).clamp(0, n as isize - 1) as usize);
        let to = match VIRTUAL_KEY(vk) {
            VK_UP => step(-(cols as isize)),
            VK_DOWN => step(cols as isize),
            VK_LEFT if cols > 1 => step(-1),
            VK_RIGHT if cols > 1 => step(1),
            VK_PRIOR => step(-(page as isize)),
            VK_NEXT => step(page as isize),
            VK_HOME => 0,
            VK_END => n.saturating_sub(1),
            VK_RETURN => {
                let list: Vec<usize> = (0..n).filter(|p| self.sel.contains(&self.shown[*p])).collect();
                if let [one] = list[..] {
                    self.open_item(one, false);
                } else {
                    // Vários de uma vez: abre só arquivos, e poucos (dezenas travariam o PC).
                    for p in list.into_iter().take(15) {
                        if self.entry(p).is_some_and(|e| !e.dir) {
                            crate::apps::launch(&self.path_at(p).to_string_lossy());
                        }
                    }
                }
                return true;
            }
            VK_BACK => {
                self.up();
                return true;
            }
            VK_DELETE => {
                self.delete(shift);
                return true;
            }
            VK_F2 => {
                self.start_rename();
                return true;
            }
            VK_F5 => {
                self.load(false);
                return true;
            }
            VK_F11 => {
                self.toggle_max(gpu);
                return true;
            }
            VK_SPACE => {
                let v = self.selected();
                if self.typed.1.is_none_or(|t| t.elapsed() > Duration::from_millis(900)) {
                    self.typed.0.clear();
                    if !v.is_empty() {
                        self.out.push(Out::QuickLook(v));
                    }
                }
                return true;
            }
            VK_ESCAPE => {
                if !self.filter.text.is_empty() {
                    self.filter.set("");
                    self.filter_changed();
                } else {
                    self.sel.clear();
                }
                return true;
            }
            _ => return false,
        };
        if n > 0 {
            self.keys = true;
            if shift {
                self.select_range(to, false);
            } else if ctrl {
                self.focus = Some(to);
            } else {
                self.select_only(to);
            }
            self.reveal(to);
        }
        true
    }

    fn toggle_hidden(&mut self) {
        self.hidden = !self.hidden;
        self.rearrange();
        self.save();
    }
}

/// Teclas que fazem alguma coisa com arquivos, abas ou janelas: segurar não repete.
fn once(vk: u16, ctrl: bool) -> bool {
    matches!(VIRTUAL_KEY(vk), VK_DELETE | VK_RETURN | VK_F2 | VK_F5 | VK_F11 | VK_SPACE) || (ctrl && b"CXVZNTWH".contains(&(vk as u8)))
}

/// `dir` é a própria pasta `f` ou fica dentro dela? (maiúsculas não contam)
fn inside(dir: &Path, f: &Path) -> bool {
    dir.ancestors().any(|a| work::same_path(a, f))
}

/// `%APPDATA%\x` → o caminho de verdade.
fn expand_vars(t: &str) -> String {
    let mut out = String::new();
    let mut rest = t;
    while let Some(a) = rest.find('%') {
        let Some(b) = rest[a + 1..].find('%') else { break };
        let name = &rest[a + 1..a + 1 + b];
        out.push_str(&rest[..a]);
        match std::env::var(name) {
            Ok(v) if !name.is_empty() => out.push_str(&v),
            _ => out.push_str(&rest[a..a + b + 2]),
        }
        rest = &rest[a + b + 2..];
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_rules() {
        let all = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        let f = |p: &str| vec![PathBuf::from(p)];
        let to = Path::new(r"D:\destino");
        assert_eq!(drop_effect(&f(r"D:\a.txt"), to, 0, all), DROPEFFECT_MOVE);
        assert_eq!(drop_effect(&f(r"C:\a.txt"), to, 0, all), DROPEFFECT_COPY);
        assert_eq!(drop_effect(&f(r"C:\a.txt"), to, 4, all), DROPEFFECT_MOVE);
        assert_eq!(drop_effect(&f(r"D:\a.txt"), to, 8, all), DROPEFFECT_COPY);
        // Já está lá, ou é a própria pasta: nada a fazer.
        assert_eq!(drop_effect(&f(r"D:\destino\a.txt"), to, 0, all), DROPEFFECT_NONE);
        assert_eq!(drop_effect(&f(r"D:\destino"), to, 0, all), DROPEFFECT_NONE);
        assert_eq!(drop_effect(&f(r"D:\"), to, 8, all), DROPEFFECT_NONE);
        // A origem só deixa copiar.
        assert_eq!(drop_effect(&f(r"D:\a.txt"), to, 0, DROPEFFECT_COPY), DROPEFFECT_COPY);
    }

    #[test]
    fn holding_a_key_and_folder_inside_itself() {
        assert!(once(VK_DELETE.0, false) && once(b'V' as u16, true));
        assert!(!once(b'V' as u16, false) && !once(VK_DOWN.0, true));
        assert!(inside(Path::new(r"D:\Fotos\2024"), Path::new(r"d:\fotos")));
        assert!(!inside(Path::new(r"D:\Fotos 2"), Path::new(r"D:\Fotos")));
    }

    #[test]
    fn variables_in_the_path() {
        let win = std::env::var("SystemRoot").unwrap();
        assert_eq!(expand_vars(r"%SystemRoot%\Web"), format!(r"{win}\Web"));
        assert_eq!(expand_vars(r"D:\100%\x"), r"D:\100%\x");
        assert_eq!(expand_vars(r"%nao_existe_isto%\x"), r"%nao_existe_isto%\x");
    }
}
