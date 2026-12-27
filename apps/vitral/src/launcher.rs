//! Busca rápida (Alt+Espaço): apps, projetos recentes, prompts prontos, histórico do que foi
//! copiado, contas, comandos e pesquisa na web.
//!
//! A janela só existe enquanto está aberta (fechada, não gasta nada). Ficam na memória só a
//! lista de apps (texto), o histórico de cópias (até 40) e os prompts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, ID2D1Bitmap1};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};

use vitral_glass::capture::Capture;
use vitral_glass::{Quality, ShapeRect};
use vitral_productivity::clips::{History, Kind, Prompts};
use vitral_productivity::projects::Project;
use vitral_productivity::{calc, search};
use vitral_render::Gpu;

use crate::apps::{self, AppRef};
use crate::draw::rect;
use crate::glasswin::{GlassWin, panel_params};
use crate::sys;
use crate::textedit::{KeyResult, TextEdit};
use crate::text;

/// Dados novos (apps ou projetos) chegaram do thread de leitura.
pub const WM_APP_SEARCH_DATA: u32 = WM_APP + 45;

const W: f32 = 680.0;
const ROW: f32 = 48.0;
const ROWS: usize = 9;
const TOP: f32 = 70.0;
/// Botão "Adicionar app" no topo da grade (x, y, largura, altura).
const ADD_BTN: (f32, f32, f32, f32) = (GW - 160.0, 20.0, 136.0, 30.0);
/// Engrenagem ao lado do "Adicionar app": abre as Configurações do Windows.
const SET_BTN: (f32, f32, f32, f32) = (GW - 198.0, 20.0, 30.0, 30.0);

fn in_btn(b: (f32, f32, f32, f32), p: (f32, f32)) -> bool {
    p.0 >= b.0 && p.0 < b.0 + b.2 && p.1 >= b.1 && p.1 < b.1 + b.3
}
const H: f32 = TOP + ROW * ROWS as f32 + 40.0;

// Grade de todos os apps (botão do dock).
const COLS: usize = 6;
const GRID_ROWS: usize = 4;
const CELL_W: f32 = 124.0;
const CELL_H: f32 = 108.0;
const GICON: f32 = 52.0;
/// Grade + índice A–Z na direita.
const GW: f32 = 20.0 * 2.0 + CELL_W * COLS as f32 + 26.0;
/// Letras do índice ("#" = números e símbolos).
const LETTERS: &str = "#ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const GH: f32 = TOP + CELL_H * GRID_ROWS as f32 + 44.0;

/// Como a busca foi aberta.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Alt+Espaço: busca de tudo.
    Search,
    /// Botão Iniciar: apps mais usados e energia.
    Start,
    /// Botão do dock: grade com todos os apps.
    Apps,
}

const G_SEARCH: &str = "\u{E721}";
const G_FOLDER: &str = "\u{E8B7}";
const G_PROMPT: &str = "\u{E82F}";
const G_PASTE: &str = "\u{E77F}";
const G_CODE: &str = "\u{E943}";
const G_ERROR: &str = "\u{E783}";
const G_LINK: &str = "\u{E71B}";
const G_CALC: &str = "\u{E8EF}";
const G_WEB: &str = "\u{E774}";
const G_CLIP: &str = "\u{E8C6}";
const G_ADD: &str = "\u{E710}";
const G_PIN: &str = "\u{E718}";
const G_APP: &str = "\u{ECAA}";
const G_FILE: &str = "\u{E8A5}";
const G_IMAGE: &str = "\u{EB9F}";
const G_RUN: &str = "\u{E756}";
const G_COPY: &str = "\u{E8C8}";

/// Projeto com o que o git diz (mudanças não salvas num commit).
#[derive(Clone, Debug)]
pub struct ProjInfo {
    pub p: Project,
    pub changes: Option<u32>,
}

/// O que fica na memória entre uma busca e outra.
pub struct SearchData {
    pub history: History,
    pub prompts: Prompts,
    apps: Arc<Mutex<Vec<(String, String)>>>,
    apps_at: Option<Instant>,
    projects: Arc<Mutex<Vec<ProjInfo>>>,
    /// Arquivos (só enquanto a busca está aberta) e os abertos por último.
    files: Arc<Mutex<Vec<PathBuf>>>,
    recent: Arc<Mutex<Vec<(String, PathBuf)>>>,
    /// Quantas vezes cada coisa foi escolhida (para subir na lista).
    usage: HashMap<String, u32>,
    usage_path: PathBuf,
    /// Apps fixados no topo da grade de todos os apps (IDs, na ordem em que foram fixados).
    grid_pins: Vec<String>,
    grid_pins_path: PathBuf,
    /// Hora do último "recortar a tela" (para avisar quando a imagem chegar).
    pub snip_at: Option<Instant>,
    /// Prateleira de arquivos e imagens copiadas (a mais nova primeiro).
    pub shelf: crate::shelf::Shelf,
    pub images: Vec<crate::shelf::ClipImage>,
    img_n: u64,
    /// Busca de arquivos pelo Everything (quando ele está aberto).
    ev: Arc<Mutex<crate::everything::Results>>,
    ev_on: bool,
    ev_gen: std::cell::Cell<u64>,
    ev_asked: std::cell::RefCell<String>,
}

impl SearchData {
    pub fn load() -> Self {
        let dir = vitral_core::paths::data_dir();
        let usage_path = dir.join("busca_uso.txt");
        let usage = std::fs::read_to_string(&usage_path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('\t').and_then(|(n, k)| Some((k.to_string(), n.parse().ok()?))))
            .collect();
        let grid_pins_path = dir.join("apps_fixados.txt");
        let grid_pins = std::fs::read_to_string(&grid_pins_path).unwrap_or_default().lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect();
        Self {
            history: History::load(Some(dir.join("copias_fixadas.txt"))),
            prompts: Prompts::load(Some(dir.join("prompts.txt"))),
            apps: Arc::new(Mutex::new(Vec::new())),
            apps_at: None,
            projects: Arc::new(Mutex::new(Vec::new())),
            files: Arc::new(Mutex::new(Vec::new())),
            recent: Arc::new(Mutex::new(Vec::new())),
            usage,
            usage_path,
            grid_pins,
            grid_pins_path,
            snip_at: None,
            shelf: crate::shelf::Shelf::load(&dir),
            images: Vec::new(),
            img_n: 0,
            ev: Arc::new(Mutex::new(Default::default())),
            ev_on: false,
            ev_gen: std::cell::Cell::new(0),
            ev_asked: std::cell::RefCell::new(String::new()),
        }
    }

    /// Guarda a imagem que acabou de ser copiada (se houver uma e puder).
    pub fn take_image(&mut self, owner: HWND) -> bool {
        self.img_n += 1;
        let Some(img) = crate::shelf::save_clipboard_image(owner, self.img_n) else { return false };
        // O Windows às vezes avisa duas vezes da mesma cópia: não guarda repetida.
        if let Some(last) = self.images.first() {
            let same = std::fs::metadata(&last.path).map(|m| m.len()).ok() == std::fs::metadata(&img.path).map(|m| m.len()).ok()
                && std::fs::read(&last.path).ok() == std::fs::read(&img.path).ok();
            if same {
                let _ = std::fs::remove_file(&img.path);
                return false;
            }
        }
        self.images.insert(0, img);
        while self.images.len() > crate::shelf::MAX_IMAGES {
            if let Some(old) = self.images.pop() {
                let _ = std::fs::remove_file(old.path);
            }
        }
        true
    }

    /// Fixa ou solta um app no topo da grade. Devolve se ficou fixado.
    fn toggle_grid_pin(&mut self, id: &str) -> bool {
        let on = match self.grid_pins.iter().position(|p| p == id) {
            Some(k) => {
                self.grid_pins.remove(k);
                false
            }
            None => {
                self.grid_pins.push(id.to_string());
                crate::sounds::play(crate::sounds::Sound::Pin);
                true
            }
        };
        let body: String = self.grid_pins.iter().map(|p| format!("{p}\n")).collect();
        let _ = vitral_core::safefile::write(&self.grid_pins_path, body);
        on
    }

    /// Guarda a nova ordem dos fixados da grade (os que não estão na lista agora ficam no fim).
    fn reorder_grid_pins(&mut self, order: Vec<String>) {
        let rest: Vec<String> = self.grid_pins.iter().filter(|p| !order.contains(p)).cloned().collect();
        self.grid_pins = order;
        self.grid_pins.extend(rest);
        let body: String = self.grid_pins.iter().map(|p| format!("{p}\n")).collect();
        let _ = vitral_core::safefile::write(&self.grid_pins_path, body);
    }

    fn used(&mut self, key: &str) {
        *self.usage.entry(key.to_string()).or_insert(0) += 1;
        let mut v: Vec<(&String, &u32)> = self.usage.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        let body: String = v.iter().take(300).map(|(k, n)| format!("{n}\t{k}\n")).collect();
        let _ = std::fs::write(&self.usage_path, body);
    }

    /// A lista de apps mudou (um app posto ou tirado): lê de novo na próxima vez.
    pub fn apps_changed(&mut self) {
        self.apps_at = None;
    }

    /// A busca fechou: solta a lista de arquivos (volta a ser lida na próxima vez).
    pub fn closed(&mut self) {
        *self.files.lock().unwrap() = Vec::new();
        *self.recent.lock().unwrap() = Vec::new();
    }

    /// Relê apps (se a lista tem mais de 5 min) e projetos, num thread à parte.
    fn refresh(&mut self, notify: HWND) {
        let apps_old = self.apps_at.is_none_or(|t| t.elapsed() > Duration::from_secs(300));
        if apps_old {
            self.apps_at = Some(Instant::now());
        }
        let (apps, projects, files, recent) = (self.apps.clone(), self.projects.clone(), self.files.clone(), self.recent.clone());
        // Com o Everything aberto, ele acha os arquivos: não precisa montar a lista própria.
        self.ev_on = crate::everything::available();
        let own_index = !self.ev_on;
        let notify = notify.0 as isize;
        let _ = std::thread::Builder::new().name("busca".into()).stack_size(512 * 1024).spawn(move || {
            let post = || unsafe {
                let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_SEARCH_DATA, WPARAM(0), LPARAM(0));
            };
            if apps_old {
                unsafe {
                    let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                }
                let mut list = apps::portable_apps();
                list.extend(apps::all_apps());
                list.sort_by_key(|a| a.0.to_lowercase());
                list.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
                *apps.lock().unwrap() = list;
                post();
            }
            let mut ps: Vec<ProjInfo> = vitral_productivity::projects::recent(12).into_iter().map(|p| ProjInfo { p, changes: None }).collect();
            *projects.lock().unwrap() = ps.clone();
            post();
            // Mudanças do git: só dos primeiros, e só onde há git.
            for pi in ps.iter_mut().take(8) {
                if pi.p.path.join(".git").exists() {
                    pi.changes = git_changes(&pi.p.path);
                }
            }
            *projects.lock().unwrap() = ps;
            post();
            *recent.lock().unwrap() = vitral_productivity::files::recent(40);
            post();
            if own_index {
                *files.lock().unwrap() = vitral_productivity::files::index(40_000);
                post();
            }
        });
    }
}

/// Quantos arquivos mudaram desde o último commit (`git status --porcelain`).
fn git_changes(dir: &Path) -> Option<u32> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["status", "--porcelain"])
        .creation_flags(0x0800_0000) // sem janela
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).lines().count() as u32)
}

#[derive(Clone, Debug, PartialEq)]
enum Item {
    App { name: String, id: String },
    Project(usize),
    Prompt(usize),
    Clip(usize),
    SavePrompt(String),
    Calc(f64),
    Web(String),
    Snip,
    Settings(&'static str, &'static str),
    File(PathBuf),
    Recent(String, PathBuf),
    Shelf(usize),
    Image(usize),
    /// Vitral Command: "brilho 40", "cor #C8A96B", "hora tóquio"...
    Command(crate::command::Out),
}

/// O que fazer depois de fechar (fora do borrow da busca).
pub enum After {
    None,
    /// Colar na janela que estava na frente.
    Paste(HWND),
    /// Fixar este app no dock (`shell:AppsFolder\<ID>`).
    PinDock(String),
    /// Vitral Command para o app executar, com a janela que estava na frente.
    Command(crate::command::Cmd, HWND),
    /// Não guardar mais as cópias deste programa (nome do .exe).
    IgnoreApp(String),
    /// Escolher um programa (portátil ou não) para pôr nos apps e reabrir a grade.
    AddApp,
}

enum ClipFilter {
    Collection(String),
    Kind(Kind),
    Pinned,
}

/// Filtro no começo da busca do histórico. Devolve o filtro e o resto do texto.
fn clip_filter(q: &str) -> (Option<ClipFilter>, String) {
    let q = q.trim();
    if let Some(name) = q.strip_prefix('#') {
        let mut it = name.splitn(2, ' ');
        let n = it.next().unwrap_or("").to_string();
        let rest = it.next().unwrap_or("").trim().to_string();
        return if n.is_empty() { (None, String::new()) } else { (Some(ClipFilter::Collection(n)), rest) };
    }
    let (first, rest) = q.split_once(' ').map(|(a, b)| (a, b.trim().to_string())).unwrap_or((q, String::new()));
    let f = match first {
        "links" | "link:" => ClipFilter::Kind(Kind::Link),
        "codigos" | "codigo:" | "code:" => ClipFilter::Kind(Kind::Code),
        "erros" | "erro:" | "errors" => ClipFilter::Kind(Kind::Error),
        "fixados" | "favoritos" | "pinned" | "favorites" => ClipFilter::Pinned,
        _ => return (None, String::new()),
    };
    (Some(f), rest)
}

pub struct Launcher {
    pub win: GlassWin,
    edit: TextEdit,
    prev_fg: HWND,
    /// Janela principal do Vitral (dona do que a busca copia, pois a da busca fecha).
    notify: HWND,
    items: Vec<(Item, u32)>,
    sel: usize,
    first: usize,
    mouse: Option<(f32, f32)>,
    hits: Vec<(usize, D2D_RECT_F)>,
    icons: HashMap<String, Option<ID2D1Bitmap1>>,
    pub dirty: bool,
    opened: Instant,
    surrogate: Option<u16>,
    hint: Option<String>,
    query: String,
    /// Aberto pelo botão Iniciar: mostra os apps mais usados e os botões de energia.
    start: bool,
    power_hits: Vec<(u8, D2D_RECT_F)>,
    /// Grade com todos os apps (aberta pelo botão do dock).
    grid: bool,
    /// Botão de energia clicado uma vez (precisa de um segundo clique para valer).
    power_armed: Option<(u8, Instant)>,
    /// Linha apertada com o mouse (para arrastar arquivos da prateleira).
    press: Option<(usize, (f32, f32))>,
    /// Arrastando para fora: perder o foco não fecha a busca.
    pub dragging: bool,
    /// Grade: app fixado sendo arrastado para mudar de lugar entre os fixados.
    pin_drag: Option<usize>,
    /// Grade: rolagem animada (em linhas), destaque que desliza até o app escolhido e o
    /// relógio das animações.
    grid_y: f32,
    hl: Option<(f32, f32)>,
    anim_at: Instant,
    /// Letras do índice A–Z que têm apps: (primeiro app com a letra, área).
    letter_hits: Vec<(usize, D2D_RECT_F)>,
    /// Fonte dos nomes da grade, que quebra em até duas linhas (criada uma vez, na escala da tela).
    name_fmt: Option<(f32, windows::Win32::Graphics::DirectWrite::IDWriteTextFormat)>,
}

/// Jeitos de abrir um app da grade.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Open {
    Normal,
    Admin,
    Folder,
}

/// Letra do índice de um nome (sem acentos; números e símbolos ficam em "#").
fn letter_of(name: &str) -> char {
    match search::normalize(name).chars().find(|c| c.is_alphanumeric()) {
        Some(c) if c.is_ascii_alphabetic() => c.to_ascii_uppercase(),
        _ => '#',
    }
}

impl Launcher {
    pub fn open(gpu: &Gpu, data: &mut SearchData, notify: HWND, prints: bool, mode: Mode) -> windows_core::Result<Self> {
        let (start, grid) = (mode == Mode::Start, mode == Mode::Apps);
        let prev_fg = unsafe { GetForegroundWindow() };
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let m = sys::monitor_info(hmon).rcWork;
        let s = sys::monitor_scale(hmon);
        let (w, h) = if grid { ((GW * s) as i32, (GH * s) as i32) } else { ((W * s) as i32, (H * s) as i32) };
        let left = m.left + ((m.right - m.left) - w) / 2;
        // A grade fica no meio da tela, acima do dock; a busca, mais para cima.
        let top = if grid { m.top + ((m.bottom - m.top) - h) / 2 } else { m.top + ((m.bottom - m.top) as f32 * 0.18) as i32 };
        let rc = RECT { left, top, right: left + w, bottom: (top + h).min(m.bottom - 8) };
        let mut params = panel_params(if grid { 24.0 } else { 18.0 });
        params.tint = [0.04, 0.045, 0.06, if grid { 0.80 } else { 0.74 }];
        let win = GlassWin::new(gpu, rc, s, true, prints, params)?;
        crate::shelf::accept_drops(win.hwnd);
        win.show_animated(true, 0.5, if grid { 0.5 } else { 0.0 });
        unsafe {
            let _ = SetForegroundWindow(win.hwnd);
            let _ = SetFocus(Some(win.hwnd));
        }
        data.refresh(notify);
        let mut l = Self {
            win,
            edit: TextEdit::new(if grid { "Buscar um app" } else { "Buscar apps, projetos, prompts, copiados… ou faça uma conta" }, false),
            prev_fg,
            notify,
            items: Vec::new(),
            sel: 0,
            first: 0,
            mouse: None,
            hits: Vec::new(),
            icons: HashMap::new(),
            dirty: true,
            opened: Instant::now(),
            surrogate: None,
            hint: None,
            query: String::new(),
            start,
            power_hits: Vec::new(),
            grid,
            power_armed: None,
            pin_drag: None,
            press: None,
            dragging: false,
            grid_y: 0.0,
            hl: None,
            anim_at: Instant::now(),
            letter_hits: Vec::new(),
            name_fmt: None,
        };
        l.rebuild(data);
        Ok(l)
    }

    pub fn hwnd(&self) -> HWND {
        self.win.hwnd
    }

    /// Refaz a lista para o texto digitado.
    pub fn rebuild(&mut self, data: &SearchData) {
        let raw = self.edit.text.clone();
        let q = search::normalize(raw.trim());
        let mut v: Vec<(Item, u32)> = Vec::new();
        if self.grid {
            // Grade: os fixados primeiro, depois todos em ordem alfabética; digitando, só os que combinam.
            let apps = data.apps.lock().unwrap();
            if q.is_empty() {
                for p in &data.grid_pins {
                    if let Some((name, id)) = apps.iter().find(|(_, id)| id == p) {
                        v.push((Item::App { name: name.clone(), id: id.clone() }, 2));
                    }
                }
                // Mais usados: completam a fileira de cima (os apps continuam também na lista A–Z).
                let row_end = (v.len() / COLS + 1) * COLS;
                let mut top: Vec<(&String, &String, u32)> = apps
                    .iter()
                    .filter(|(_, id)| !data.grid_pins.contains(id))
                    .filter_map(|(n, id)| data.usage.get(id).filter(|u| **u >= 2).map(|u| (n, id, *u)))
                    .collect();
                top.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
                for (n, id, _) in top.into_iter().take(row_end - v.len()) {
                    v.push((Item::App { name: n.clone(), id: id.clone() }, 3));
                }
            }
            for (name, id) in apps.iter() {
                if q.is_empty() && data.grid_pins.contains(id) {
                    continue;
                }
                let sc = if q.is_empty() { 1 } else { search::score(&q, &search::normalize(name)) };
                if sc > 0 {
                    v.push((Item::App { name: name.clone(), id: id.clone() }, sc));
                }
            }
            drop(apps);
            if !q.is_empty() {
                v.sort_by(|a, b| b.1.cmp(&a.1));
            }
            self.items = v;
            self.query = raw;
            self.sel = 0;
            self.first = 0;
            // Nova busca: a lista começa do topo na hora (sem rolar até lá).
            self.grid_y = 0.0;
            self.hl = None;
            self.dirty = true;
            return;
        }
        let boost = |key: &str| data.usage.get(key).map_or(0, |n| (*n).min(20) * 2);
        let projects = data.projects.lock().unwrap().clone();
        if q.is_empty() && self.start {
            // Menu Iniciar: os apps mais usados, depois projetos e arquivos recentes.
            let apps = data.apps.lock().unwrap();
            let mut top: Vec<(&String, &String, u32)> = apps.iter().filter_map(|(n, id)| data.usage.get(id).map(|u| (n, id, *u))).collect();
            top.sort_by(|a, b| b.2.cmp(&a.2));
            for (n, id, _) in top.into_iter().take(5) {
                v.push((Item::App { name: n.clone(), id: id.clone() }, 0));
            }
            drop(apps);
            for (i, _) in projects.iter().enumerate().take(2) {
                v.push((Item::Project(i), 0));
            }
            for (n, p) in data.recent.lock().unwrap().iter().take(4) {
                v.push((Item::Recent(n.clone(), p.clone()), 0));
            }
            // Depois, todos os apps em ordem alfabética (role para ver).
            let shown: std::collections::HashSet<String> = v.iter().filter_map(|(it, _)| if let Item::App { id, .. } = it { Some(id.clone()) } else { None }).collect();
            for (n, id) in data.apps.lock().unwrap().iter() {
                if !shown.contains(id) {
                    v.push((Item::App { name: n.clone(), id: id.clone() }, 0));
                }
            }
        } else if q.is_empty() {
            for (i, _) in data.shelf.files.iter().enumerate() {
                v.push((Item::Shelf(i), 0));
            }
            v.push((Item::Snip, 0));
            for (i, _) in data.images.iter().enumerate().take(2) {
                v.push((Item::Image(i), 0));
            }
            for (i, _) in projects.iter().enumerate().take(4) {
                v.push((Item::Project(i), 0));
            }
            for (i, _) in data.prompts.items.iter().enumerate().take(3) {
                v.push((Item::Prompt(i), 0));
            }
            for (i, _) in data.history.items.iter().enumerate().take(8) {
                v.push((Item::Clip(i), 0));
            }
        } else {
            let last = data.history.items.first().map(|c| c.text.clone());
            for (k, o) in crate::command::parse(raw.trim(), last.as_deref()).into_iter().enumerate() {
                v.push((Item::Command(o), 1200 - k as u32));
            }
            if let Some(r) = calc::eval(raw.trim()) {
                v.push((Item::Calc(r), 1000));
            }
            for (i, p) in data.shelf.files.iter().enumerate() {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let sc = search::score(&q, &search::normalize(&name)).max(search::score(&q, "prateleira"));
                if sc > 0 {
                    v.push((Item::Shelf(i), sc + 5));
                }
            }
            if ["imagem", "imagens", "print", "foto", "image", "copiado"].iter().any(|k| search::score(&q, k) >= 80) {
                for (i, _) in data.images.iter().enumerate() {
                    v.push((Item::Image(i), 85));
                }
            }
            for (name, id) in data.apps.lock().unwrap().iter() {
                let sc = search::score(&q, &search::normalize(name));
                if sc > 0 {
                    v.push((Item::App { name: name.clone(), id: id.clone() }, sc + 6 + boost(id)));
                }
            }
            for (i, p) in projects.iter().enumerate() {
                let sc = search::score(&q, &search::normalize(&p.p.name));
                if sc > 0 {
                    v.push((Item::Project(i), sc + 4 + boost(&p.p.path.to_string_lossy())));
                }
            }
            for (i, t) in data.prompts.items.iter().enumerate() {
                let sc = search::score(&q, &search::normalize(t)).min(60);
                if sc >= 60 {
                    v.push((Item::Prompt(i), sc));
                }
            }
            // Arquivos: os abertos por último valem mais.
            let mut nf = 0;
            for (n, p) in data.recent.lock().unwrap().iter() {
                let sc = search::score(&q, &search::normalize(n));
                if sc >= 60 {
                    v.push((Item::Recent(n.clone(), p.clone()), sc + 2));
                    nf += 1;
                }
            }
            // "pdfs de ontem", "fotos de dezembro": filtros de tipo, data, tamanho e pasta.
            let smart = crate::nlsearch::parse(raw.trim(), crate::nlsearch::today());
            if data.ev_on && q.chars().count() >= 2 {
                let want = smart.as_ref().map_or_else(|| raw.trim().to_string(), |s| s.everything());
                let r = data.ev.lock().unwrap();
                if r.query == want && smart.is_some() {
                    // Pedido entendido: vale a ordem do Everything (mais novos primeiro).
                    for (k, (p, _)) in r.items.iter().take(8usize.saturating_sub(nf)).enumerate() {
                        v.push((Item::File(p.clone()), 92 - k as u32));
                    }
                } else if r.query == want {
                    let mut found: Vec<(u32, &PathBuf)> = r
                        .items
                        .iter()
                        .map(|(p, _)| (p.file_name().map_or(0, |n| search::score(&q, &search::normalize(&n.to_string_lossy()))).max(45), p))
                        .collect();
                    // Mesma nota: o Everything já mandou os mais recentes primeiro.
                    found.sort_by(|a, b| b.0.cmp(&a.0));
                    for (sc, p) in found.into_iter().take(8usize.saturating_sub(nf)) {
                        v.push((Item::File(p.clone()), sc.saturating_sub(8)));
                    }
                } else if *data.ev_asked.borrow() != want {
                    drop(r);
                    let g = data.ev_gen.get() + 1;
                    data.ev_gen.set(g);
                    *data.ev_asked.borrow_mut() = want.clone();
                    crate::everything::query(want, g, 40, data.ev.clone(), self.notify, WM_APP_SEARCH_DATA);
                }
            } else if let Some(sm) = &smart {
                // Sem o Everything: confere a lista própria de arquivos (só os do tipo certo leem a data).
                let files = data.files.lock().unwrap();
                let mut hits: Vec<(std::time::SystemTime, &PathBuf)> = files
                    .iter()
                    .filter(|p| sm.matches(p))
                    .take(200)
                    .map(|p| (std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p))
                    .collect();
                hits.sort_by(|a, b| b.0.cmp(&a.0));
                for (k, (_, p)) in hits.into_iter().take(8usize.saturating_sub(nf)).enumerate() {
                    v.push((Item::File(p.clone()), 92 - k as u32));
                }
            } else if q.chars().count() >= 2 {
                let mut found: Vec<(u32, &PathBuf)> = Vec::new();
                let files = data.files.lock().unwrap();
                for p in files.iter() {
                    let Some(name) = p.file_name() else { continue };
                    let sc = search::score(&q, &search::normalize(&name.to_string_lossy()));
                    if sc >= 60 {
                        found.push((sc, p));
                    }
                }
                found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.as_os_str().len().cmp(&b.1.as_os_str().len())));
                for (sc, p) in found.into_iter().take(8usize.saturating_sub(nf)) {
                    v.push((Item::File(p.clone()), sc.saturating_sub(8)));
                }
            }
            // "#nome": a coleção primeiro (e Ctrl+P fixa nela); "links", "codigos", "erros", "fixados": só esse tipo.
            let (filter, rest) = clip_filter(&q);
            for (i, c) in data.history.items.iter().enumerate() {
                let keep = match &filter {
                    Some(ClipFilter::Collection(name)) => {
                        if search::normalize(&c.collection) == *name {
                            v.push((Item::Clip(i), 1100 - i.min(100) as u32));
                            continue;
                        }
                        rest.is_empty() || search::normalize(&c.text).contains(rest.as_str())
                    }
                    Some(ClipFilter::Kind(k)) => c.kind == *k && (rest.is_empty() || search::normalize(&c.text).contains(rest.as_str())),
                    Some(ClipFilter::Pinned) => c.pinned && (rest.is_empty() || search::normalize(&c.text).contains(rest.as_str())),
                    None => search::normalize(&c.text).contains(&q),
                };
                if keep {
                    let base = if filter.is_some() { 1000 - i.min(100) as u32 } else { 65 };
                    v.push((Item::Clip(i), base + if c.pinned { 5 } else { 0 }));
                }
            }
            for (label, words, uri) in COMMANDS {
                let sc = words.split(' ').map(|w| search::score(&q, w)).max().unwrap_or(0).max(search::score(&q, &search::normalize(label)));
                if sc > 0 {
                    v.push((Item::Settings(label, uri), sc));
                }
            }
            if ["recortar", "print", "captura", "screenshot", "tela"].iter().any(|w| search::score(&q, w) >= 80) {
                v.push((Item::Snip, 75));
            }
            v.sort_by(|a, b| b.1.cmp(&a.1));
            v.truncate(30);
            v.push((Item::Web(raw.trim().to_string()), 1));
            if raw.trim().chars().count() >= 8 {
                v.push((Item::SavePrompt(raw.trim().to_string()), 0));
            }
        }
        self.items = v;
        self.query = raw;
        self.sel = 0;
        self.first = 0;
        self.dirty = true;
    }

    fn label(&self, data: &SearchData, it: &Item) -> (String, String, &'static str) {
        let one = |t: &str| -> String {
            let line: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if line.chars().count() > 90 { line.chars().take(88).collect::<String>() + "…" } else { line }
        };
        let projects = data.projects.lock().unwrap();
        match it {
            Item::App { name, .. } => (name.clone(), "App".into(), G_APP),
            Item::Project(i) => match projects.get(*i) {
                Some(p) => {
                    let mut sub = String::from("Projeto");
                    if let Some(b) = &p.p.branch {
                        sub.push_str(&format!(" · {b}"));
                    }
                    match p.changes {
                        Some(0) => sub.push_str(" · tudo salvo no git"),
                        Some(1) => sub.push_str(" · 1 arquivo mudado"),
                        Some(n) => sub.push_str(&format!(" · {n} arquivos mudados")),
                        None => {}
                    }
                    sub.push_str(&format!(" · {}", p.p.path.display()));
                    (p.p.name.clone(), sub, G_FOLDER)
                }
                None => (String::new(), String::new(), G_FOLDER),
            },
            Item::Prompt(i) => (one(data.prompts.items.get(*i).map_or("", |s| s)), "Prompt pronto · Enter cola".into(), G_PROMPT),
            Item::Clip(i) => match data.history.items.get(*i) {
                Some(c) => {
                    let (k, g) = match c.kind {
                        Kind::Code => ("código", G_CODE),
                        Kind::Error => ("erro", G_ERROR),
                        Kind::Link => ("link", G_LINK),
                        Kind::Text => ("texto", G_PASTE),
                    };
                    let lines = c.text.lines().count();
                    let extra = if lines > 1 { format!(" · {lines} linhas") } else { String::new() };
                    let pin = match (c.pinned, c.collection.is_empty()) {
                        (true, false) => format!(" · #{}", c.collection),
                        (true, true) => " · fixado".to_string(),
                        _ => String::new(),
                    };
                    (one(&c.text), format!("Copiado · {k}{extra}{pin}"), if c.pinned { G_PIN } else { g })
                }
                None => (String::new(), String::new(), G_PASTE),
            },
            Item::SavePrompt(t) => (crate::text::trf("Guardar como prompt: {}", &one(t)), "Fica na lista de prompts prontos".into(), G_ADD),
            Item::Calc(r) => (format!("= {}", calc::format(*r)), "Conta · Enter copia o resultado".into(), G_CALC),
            Item::Web(t) => (crate::text::trf("Pesquisar na web: {}", &one(t)), "Abre no navegador".into(), G_WEB),
            Item::Snip => ("Recortar a tela para a IA".into(), "Escolha a área; a imagem fica pronta para colar (Ctrl+V)".into(), G_CLIP),
            Item::Settings(label, _) => ((*label).into(), "Configurações do Windows".into(), "\u{E713}"),
            Item::File(p) => {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let kind = if p.is_dir() { "Pasta" } else { "Arquivo" };
                (name, format!("{kind} · {}", p.parent().map(|d| d.display().to_string()).unwrap_or_default()), if p.is_dir() { G_FOLDER } else { G_FILE })
            }
            Item::Recent(n, _) => (n.clone(), "Aberto recentemente".into(), G_FILE),
            Item::Shelf(i) => match data.shelf.files.get(*i) {
                Some(p) => (
                    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                    format!("Prateleira · {}", p.parent().map(|d| d.display().to_string()).unwrap_or_default()),
                    G_FILE,
                ),
                None => (String::new(), String::new(), G_FILE),
            },
            Item::Image(i) => match data.images.get(*i) {
                Some(img) => (format!("Imagem copiada · {} × {}", img.w, img.h), "Copiado · Enter cola".into(), G_IMAGE),
                None => (String::new(), String::new(), G_IMAGE),
            },
            Item::Command(crate::command::Out::Run { title, sub, .. }) => (title.clone(), sub.clone(), G_RUN),
            Item::Command(crate::command::Out::Copy { title, sub, .. }) => (title.clone(), sub.clone(), G_COPY),
            Item::Command(crate::command::Out::Paste { title, sub, .. }) => (title.clone(), sub.clone(), G_PASTE),
        }
    }

    fn hint_for(&self, it: Option<&Item>) -> &'static str {
        match it {
            Some(Item::Project(_)) => "Enter editor  ·  Shift+Enter terminal  ·  Alt+Enter Claude Code  ·  Ctrl+Enter pasta",
            Some(Item::Clip(_)) => "Enter cola  ·  Ctrl+Enter só copia  ·  Ctrl+P fixa  ·  Ctrl+I ignora o app  ·  Ctrl+Del apaga",
            Some(Item::Prompt(_)) => "Enter cola  ·  Ctrl+Enter só copia  ·  Ctrl+Del apaga",
            Some(Item::Shelf(_)) => "Enter abre  ·  arraste para fora  ·  Ctrl+Enter mostra na pasta  ·  Ctrl+Del tira",
            Some(Item::Image(_)) => "Enter cola  ·  Ctrl+P fixa na tela  ·  Ctrl+T copia o texto  ·  Ctrl+Del apaga",
            Some(Item::File(_) | Item::Recent(..)) => "Enter abre  ·  Ctrl+Enter mostra na pasta  ·  Shift+Enter copia o caminho",
            _ => "Enter abre  ·  ↑ ↓ escolhe  ·  Esc fecha",
        }
    }

    pub fn frame(&mut self, gpu: &Gpu, capture: Option<&Capture>, quality: Quality, data: &SearchData) -> windows_core::Result<()> {
        if self.grid {
            return self.frame_grid(gpu, capture, quality, data);
        }
        // A janela cresce e encolhe com o número de resultados.
        let s = self.win.scale;
        let ph = TOP + ROW * self.items.len().clamp(1, ROWS) as f32 + 40.0;
        let mut rc = self.win.rect;
        rc.bottom = rc.top + (ph * s) as i32;
        self.win.move_to(gpu, rc)?;
        let (w, h) = self.win.size_px();
        let shape = ShapeRect { x: 0.0, y: 0.0, w, h };
        let cursor = self.mouse.map(|(x, y)| (x * s, y * s));
        let cursor_pt = self.mouse;
        let rows: Vec<(String, String, &'static str, Option<String>)> = self
            .items
            .iter()
            .skip(self.first)
            .take(ROWS)
            .map(|(it, _)| {
                let (a, b, g) = self.label(data, it);
                let icon = match it {
                    Item::App { id, .. } => Some(apps::app_launch(&id)),
                    Item::File(p) | Item::Recent(_, p) => Some(p.to_string_lossy().into_owned()),
                    Item::Shelf(i) => data.shelf.files.get(*i).map(|p| p.to_string_lossy().into_owned()),
                    Item::Image(i) => data.images.get(*i).map(|m| format!("thumb:{}", m.path.display())),
                    _ => None,
                };
                (a, b, g, icon)
            })
            .collect();
        // Ícones dos apps visíveis (carregados só quando aparecem).
        let px = (30.0 * s) as u32;
        for (_, _, _, icon) in &rows {
            if let Some(id) = icon {
                if !self.icons.contains_key(id) && self.icons.len() < 200 {
                    let bmp = match id.strip_prefix("thumb:") {
                        Some(p) => apps::load_thumb(gpu, p, px),
                        None => apps::load_icon(gpu, &AppRef { launch: id.clone(), name: String::new(), exe: None, aumid: None }, px),
                    };
                    self.icons.insert(id.clone(), bmp);
                }
            }
        }
        let sel = self.sel.saturating_sub(self.first);
        let hover = self.mouse.and_then(|(x, y)| self.hits.iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(i, _)| *i));
        let hint = match self.power_armed.filter(|(_, t)| t.elapsed() < Duration::from_secs(4)) {
            Some((k, _)) => crate::text::trf("Clique de novo para {}", &vitral_core::i18n::tr(POWER[k as usize].1)),
            None => self.hint.clone().unwrap_or_else(|| self.hint_for(self.items.get(self.sel).map(|x| &x.0)).to_string()),
        };
        let dw = gpu.dwrite.clone();
        let icons = &self.icons;
        let edit = &mut self.edit;
        let mut hits = Vec::new();
        let first = self.first;
        let total = self.items.len();
        let start = self.start;
        let armed = self.power_armed.filter(|(_, t)| t.elapsed() < Duration::from_secs(4)).map(|(k, _)| k);
        let mut phits = Vec::new();
        self.win.draw(gpu, capture, quality, shape, cursor, |c| {
            let sr = |r: D2D_RECT_F| D2D_RECT_F { left: c.s(r.left), top: c.s(r.top), right: c.s(r.right), bottom: c.s(r.bottom) };
            // Caixa de busca.
            c.white(0.55);
            text::draw(c.d2d, &c.fonts.icon, c.brush, G_SEARCH, sr(rect(20.0, 14.0, 30.0, 40.0)));
            edit.draw(c, &dw, &c.fonts.title, sr(rect(54.0, 18.0, W - 74.0, 32.0)), true, false);
            c.white(0.1);
            c.fill_round(sr(rect(16.0, TOP - 6.0, W - 32.0, 1.0)), 0.0);
            for (k, (title, sub, glyph, icon)) in rows.iter().enumerate() {
                let y = TOP + k as f32 * ROW;
                let r = rect(10.0, y, W - 20.0, ROW - 4.0);
                // Escolhido e mouse em cima acendem e apagam aos poucos.
                let a = crate::hoverfx::mix(&rect(r.left, r.top + 9000.0, r.right - r.left, r.bottom - r.top), k == sel, 0.0, 0.14)
                    .max(crate::hoverfx::mix(&r, hover == Some(first + k), 0.0, 0.08));
                if a > 0.002 {
                    c.white(a);
                    c.fill_round(sr(r), c.s(10.0));
                }
                hits.push((first + k, r));
                let ir = rect(24.0, y + 7.0, 30.0, 30.0);
                match icon.as_ref().and_then(|id| icons.get(id)).and_then(|b| b.as_ref()) {
                    Some(bmp) => unsafe {
                        c.d2d.DrawBitmap(bmp, Some(&sr(ir)), c.alpha, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                    },
                    None => {
                        c.white(0.08);
                        c.fill_round(sr(ir), c.s(8.0));
                        c.white(0.85);
                        text::draw(c.d2d, &c.fonts.icon, c.brush, glyph, sr(rect(24.0, y + 5.0, 30.0, 34.0)));
                    }
                }
                c.white(0.95);
                text::draw(c.d2d, &c.fonts.body, c.brush, title, sr(rect(66.0, y + 5.0, W - 100.0, 20.0)));
                c.white(0.5);
                text::draw(c.d2d, &c.fonts.small, c.brush, sub, sr(rect(66.0, y + 25.0, W - 100.0, 16.0)));
            }
            if total > ROWS {
                // Barrinha de rolagem.
                let track = ROW * ROWS as f32 - 8.0;
                let hh = (track * ROWS as f32 / total as f32).max(18.0);
                let yy = TOP + (track - hh) * first as f32 / (total - ROWS) as f32;
                c.white(0.18);
                c.fill_round(sr(rect(W - 8.0, yy, 3.0, hh)), c.s(1.5));
            }
            c.white(0.42);
            let hint_w = if start { W - 48.0 - 4.0 * 34.0 } else { W - 48.0 };
            text::draw(c.d2d, &c.fonts.small, c.brush, &hint, sr(rect(24.0, ph - 30.0, hint_w, 18.0)));
            if start {
                for (k, g) in POWER.iter().enumerate() {
                    let r = rect(W - 24.0 - (4 - k) as f32 * 34.0, ph - 36.0, 30.0, 28.0);
                    let on = armed == Some(k as u8);
                    if on {
                        c.color(1.0, 0.42, 0.42, 0.9);
                    } else {
                        c.white(crate::hoverfx::mix(&r, hover_power(&cursor_pt, &r), 0.07, 0.16));
                    }
                    c.fill_round(sr(r), c.s(8.0));
                    c.white(0.9);
                    text::draw(c.d2d, &c.fonts.icon, c.brush, g.0, sr(rect(r.left, r.top + 1.0, 30.0, 28.0)));
                    phits.push((k as u8, r));
                }
            }
        })?;
        self.hits = hits;
        self.power_hits = phits;
        // Logo ao abrir a captura ainda está chegando: redesenha o fundo por um instante.
        let fresh = self.opened.elapsed() < Duration::from_millis(500);
        self.dirty = fresh;
        if fresh {
            self.win.bg_dirty = true;
        }
        Ok(())
    }

    /// Grade de todos os apps: ícones grandes com o nome embaixo.
    fn frame_grid(&mut self, gpu: &Gpu, capture: Option<&Capture>, quality: Quality, data: &SearchData) -> windows_core::Result<()> {
        let s = self.win.scale;
        let (w, h) = self.win.size_px();
        let shape = ShapeRect { x: 0.0, y: 0.0, w, h };
        let cursor = self.mouse.map(|(x, y)| (x * s, y * s));
        let page = COLS * GRID_ROWS;
        let total = self.items.len();
        // Animações no ritmo do monitor: a rolagem e o destaque correm atrás do alvo e assentam.
        let now = Instant::now();
        let dt = now.duration_since(self.anim_at).as_secs_f32().min(0.05);
        self.anim_at = now;
        let target_y = (self.first / COLS) as f32;
        if (self.grid_y - target_y).abs() > 3.0 {
            // Pulo longo (letra do índice, Home/End): chega perto na hora e desliza o resto.
            self.grid_y = target_y - (target_y - self.grid_y).signum() * 3.0;
        }
        self.grid_y += (target_y - self.grid_y) * (1.0 - (-dt * 16.0).exp());
        if (self.grid_y - target_y).abs() < 0.002 {
            self.grid_y = target_y;
        }
        let pos = |i: usize| ((i % COLS) as f32 * CELL_W, (i / COLS) as f32 * CELL_H);
        let want = pos(self.sel.min(total.saturating_sub(1)));
        let hl = match self.hl {
            Some((x, y)) if (x - want.0).abs() < CELL_W * 3.0 && (y - want.1).abs() < CELL_H * 3.0 => {
                let k = 1.0 - (-dt * 22.0).exp();
                let (nx, ny) = (x + (want.0 - x) * k, y + (want.1 - y) * k);
                if (nx - want.0).abs() < 0.3 && (ny - want.1).abs() < 0.3 { want } else { (nx, ny) }
            }
            _ => want,
        };
        self.hl = Some(hl);
        let grid_y = self.grid_y;
        // Linhas visíveis (uma a mais enquanto a rolagem está no meio do caminho).
        let row0 = grid_y.floor() as usize;
        let cells: Vec<(usize, String, String, bool, bool, f32, f32, usize)> = (row0 * COLS..((row0 + GRID_ROWS + 1) * COLS).min(total))
            .filter_map(|i| match &self.items[i].0 {
                Item::App { name, id } => {
                    let frequent = self.items[i].1 == 3;
                    let row = i / COLS;
                    let x = 20.0 + (i % COLS) as f32 * CELL_W;
                    let y = TOP + (row as f32 - grid_y) * CELL_H;
                    Some((i, name.clone(), apps::app_launch(&id), data.grid_pins.contains(id), frequent, x, y, row - row0))
                }
                _ => None,
            })
            .collect();
        // Ícones carregados aos poucos (10 por quadro), para a grade abrir na hora.
        let px = (GICON * s) as u32;
        let mut pending = false;
        let mut loaded = 0;
        let t0 = Instant::now();
        for (_, _, id, ..) in &cells {
            if !self.icons.contains_key(id) {
                // E no máximo uns 24 ms por quadro: ícone lento não trava a interface.
                if loaded < 10 && t0.elapsed() < Duration::from_millis(24) {
                    let bmp = apps::load_icon(gpu, &AppRef { launch: id.clone(), name: String::new(), exe: None, aumid: None }, px);
                    self.icons.insert(id.clone(), bmp);
                    loaded += 1;
                } else {
                    pending = true;
                }
            }
        }
        // Índice A–Z (só com a lista inteira e mais apps do que cabem): primeiro app de cada letra,
        // fora os fixados no topo.
        let mut firsts: Vec<Option<usize>> = vec![None; LETTERS.len()];
        let show_index = self.edit.text.trim().is_empty() && total > page;
        if show_index {
            for (i, (it, sc)) in self.items.iter().enumerate() {
                if let (Item::App { name, .. }, 1) = (it, sc) {
                    if let Some(k) = LETTERS.find(letter_of(name)) {
                        firsts[k].get_or_insert(i);
                    }
                }
            }
        }
        let current = match self.items.get(self.sel) {
            Some((Item::App { name, .. }, 1)) => Some(letter_of(name)),
            _ => None,
        };
        let hover = self.mouse.and_then(|(x, y)| self.hits.iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(i, _)| *i));
        let hover_letter = self.mouse.and_then(|(x, y)| self.letter_hits.iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(i, _)| *i));
        let loading = data.apps.lock().unwrap().is_empty();
        let add_hover = self.mouse.is_some_and(|(x, y)| x >= ADD_BTN.0 && x < ADD_BTN.0 + ADD_BTN.2 && y >= ADD_BTN.1 && y < ADD_BTN.1 + ADD_BTN.3);
        let add_label = vitral_core::i18n::tr("Adicionar app").into_owned();
        let set_hover = self.mouse.is_some_and(|p| in_btn(SET_BTN, p));
        let hint = self.hint.clone().unwrap_or_else(|| {
            // Com o mouse num fixado: ensina a arrastar para mudar a ordem.
            if hover.is_some_and(|i| self.items.get(i).is_some_and(|it| it.1 == 2)) {
                "Arraste os fixados para mudar a ordem  ·  botão direito: mais opções".to_string()
            } else {
                "Enter abre  ·  Ctrl+Shift+Enter como administrador  ·  Ctrl+Enter mostra o arquivo  ·  botão direito: mais opções  ·  Esc fecha".to_string()
            }
        });
        let count = if loading { String::new() } else { crate::text::trf("{} apps", &total.to_string()) };
        // Movimento reduzido: as linhas já aparecem prontas (sem a cascata).
        let t_open = if crate::appearance::reduced_motion() { 60.0 } else { self.opened.elapsed().as_secs_f32() };
        if self.name_fmt.as_ref().is_none_or(|(sc, _)| *sc != s) {
            use windows::Win32::Graphics::DirectWrite::*;
            self.name_fmt = text::format(&gpu.dwrite, w!("Segoe UI"), DWRITE_FONT_WEIGHT_NORMAL, 12.5 * s, DWRITE_TEXT_ALIGNMENT_CENTER)
                .and_then(|f| unsafe { f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP) }.map(|_| (s, f)))
                .ok();
        }
        let name_fmt = self.name_fmt.as_ref().map(|(_, f)| f.clone());
        let dw = gpu.dwrite.clone();
        let pin_drag = self.pin_drag;
        let icons = &self.icons;
        let edit = &mut self.edit;
        let (sel, first) = (self.sel, self.first);
        let mut hits = Vec::new();
        let mut letter_hits = Vec::new();
        self.win.draw(gpu, capture, quality, shape, cursor, |c| {
            let sr = |r: D2D_RECT_F| D2D_RECT_F { left: c.s(r.left), top: c.s(r.top), right: c.s(r.right), bottom: c.s(r.bottom) };
            c.white(0.55);
            text::draw(c.d2d, &c.fonts.icon, c.brush, G_SEARCH, sr(rect(20.0, 14.0, 30.0, 40.0)));
            edit.draw(c, &dw, &c.fonts.title, sr(rect(54.0, 18.0, SET_BTN.0 - 64.0, 32.0)), true, false);
            // Rodapé: uma faixa mais clara com as dicas e quantos apps há.
            c.white(0.035);
            unsafe { c.d2d.FillRectangle(&sr(rect(0.0, GH - 42.0, GW, 42.0)), c.brush) };
            c.white(0.07);
            unsafe { c.d2d.FillRectangle(&sr(rect(0.0, GH - 42.0, GW, 1.0)), c.brush) };
            c.white(0.5);
            text::draw(c.d2d, &c.fonts.small_right, c.brush, &count, sr(rect(GW - 126.0, GH - 32.0, 102.0, 20.0)));
            // Botão para pôr programas que não aparecem sozinhos (portáteis, por exemplo).
            let (bx, by, bw, bh) = ADD_BTN;
            c.white(crate::hoverfx::mix(&sr(rect(bx, by, bw, bh)), add_hover, 0.1, 0.2));
            c.fill_round(sr(rect(bx, by, bw, bh)), c.s(bh * 0.5));
            c.white(if add_hover { 0.95 } else { 0.75 });
            text::draw(c.d2d, &c.fonts.small_icon, c.brush, "\u{E710}", sr(rect(bx + 12.0, by + 8.0, 14.0, 14.0)));
            text::draw(c.d2d, &c.fonts.small, c.brush, &add_label, sr(rect(bx + 32.0, by + 7.0, bw - 38.0, 16.0)));
            // Engrenagem redonda: Configurações do Windows.
            let (gx, gy, gw2, gh2) = SET_BTN;
            c.white(crate::hoverfx::mix(&sr(rect(gx, gy, gw2, gh2)), set_hover, 0.1, 0.2));
            c.fill_round(sr(rect(gx, gy, gw2, gh2)), c.s(gh2 * 0.5));
            c.white(if set_hover { 0.95 } else { 0.75 });
            text::draw(c.d2d, &c.fonts.small_icon, c.brush, "\u{E713}", sr(rect(gx + 8.0, gy + 8.0, 14.0, 14.0)));
            c.white(0.1);
            c.fill_round(sr(rect(16.0, TOP - 6.0, GW - 32.0, 1.0)), 0.0);
            if cells.is_empty() {
                c.white(0.55);
                let msg = if loading { "Lendo os apps…" } else { "Nenhum app com esse nome" };
                text::draw(c.d2d, &c.fonts.body_center, c.brush, msg, sr(rect(0.0, TOP + 60.0, GW, 24.0)));
            }
            // A grade rola por baixo de um recorte (as linhas entram e saem suaves).
            let clip = sr(rect(0.0, TOP - 4.0, GW, CELL_H * GRID_ROWS as f32 + 2.0));
            unsafe { c.d2d.PushAxisAlignedClip(&clip, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
            // Destaque do escolhido: desliza de um app para o outro.
            if !cells.is_empty() && sel < total {
                let (hx, hy) = (20.0 + hl.0, TOP + hl.1 - grid_y * CELL_H);
                let box_ = sr(rect(hx + 4.0, hy, CELL_W - 8.0, CELL_H - 4.0));
                c.accent(0.20);
                c.fill_round(box_, c.s(16.0));
                c.white(0.05);
                c.fill_round(box_, c.s(16.0));
                c.accent(0.55);
                let line = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: box_.left + 0.5, top: box_.top + 0.5, right: box_.right - 0.5, bottom: box_.bottom - 0.5 }, radiusX: c.s(16.0), radiusY: c.s(16.0) };
                unsafe { c.d2d.DrawRoundedRectangle(&line, c.brush, c.s(1.0), None) };
            }
            for (i, name, id, pinned, frequent, x, y, vis_row) in &cells {
                // Abrindo: a onda sai do canto de cima e os ícones crescem até o tamanho certo.
                let a = ((t_open - *vis_row as f32 * 0.032 - (*i % COLS) as f32 * 0.014) / 0.26).clamp(0.0, 1.0);
                let a = 1.0 - (1.0 - a).powi(3);
                let cc = crate::draw::Ctx { d2d: c.d2d, brush: c.brush, fonts: c.fonts, scale: c.scale, alpha: c.alpha * a };
                let y0 = *y;
                let y = y0 + (1.0 - a) * 14.0;
                let r = rect(*x, y, CELL_W, CELL_H - 4.0);
                // Chave do realce: a célula parada (sem o deslize de abertura).
                let key = rect(*x, y0, CELL_W, CELL_H - 4.0);
                let hv = crate::hoverfx::level(&key, hover == Some(*i) && *i != sel);
                let sv = crate::hoverfx::level(&rect(key.left, key.top + 9000.0, CELL_W, CELL_H - 4.0), *i == sel);
                if hv > 0.002 {
                    cc.white(0.07 * hv);
                    cc.fill_round(sr(rect(r.left + 4.0, r.top, CELL_W - 8.0, CELL_H - 4.0)), c.s(16.0));
                }
                if r.bottom > TOP - 4.0 && r.top < TOP + CELL_H * GRID_ROWS as f32 {
                    hits.push((*i, r));
                }
                // O ícone cresce um pouco com o mouse em cima e no escolhido.
                let lifted = pin_drag == Some(*i);
                // Cresce aos poucos (sem pular) ao virar o escolhido ou ganhar o mouse.
                let grow = if lifted { 10.0 } else { (4.0 * sv).max(3.0 * hv) - (1.0 - a) * 14.0 };
                let gi = GICON + grow;
                let ir = rect(r.left + (CELL_W - gi) * 0.5, r.top + 9.0 - grow * 0.5 - if lifted { 6.0 } else { 0.0 }, gi, gi);
                if lifted {
                    // Sombra embaixo do ícone levantado.
                    cc.color(0.0, 0.0, 0.02, 0.28);
                    cc.fill_round(sr(rect(ir.left + 6.0, ir.bottom - 2.0, gi - 12.0, 8.0)), c.s(4.0));
                }
                match icons.get(id).and_then(|b| b.as_ref()) {
                    Some(bmp) => unsafe {
                        c.d2d.DrawBitmap(bmp, Some(&sr(ir)), cc.alpha, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                    },
                    None => {
                        cc.white(0.08);
                        cc.fill_round(sr(ir), c.s(12.0));
                        cc.white(0.85);
                        text::draw(c.d2d, &c.fonts.icon_big, c.brush, G_APP, sr(rect(ir.left, ir.top + 8.0, gi, gi - 8.0)));
                    }
                }
                // Alfinete só com o mouse em cima ou no escolhido: a grade fica limpa.
                let mark = hv.max(sv);
                if *pinned && mark > 0.01 {
                    cc.accent(mark);
                    text::draw(c.d2d, &c.fonts.small_icon, c.brush, G_PIN, sr(rect(r.left + CELL_W - 30.0, r.top + 6.0, 16.0, 16.0)));
                } else if *frequent && !*pinned {
                    // Mais usados: um reloginho discreto no canto.
                    cc.white(0.5);
                    text::draw(c.d2d, &c.fonts.small_icon, c.brush, "\u{E823}", sr(rect(r.left + CELL_W - 30.0, r.top + 6.0, 16.0, 16.0)));
                }
                // Nome em até duas linhas.
                let short: String = if name.chars().count() > 30 { name.chars().take(29).collect::<String>() + "…" } else { name.clone() };
                cc.white(if *i == sel { 1.0 } else { 0.88 });
                text::draw(c.d2d, name_fmt.as_ref().unwrap_or(&c.fonts.body_center), c.brush, &short, sr(rect(r.left + 6.0, r.top + 9.0 + GICON + 6.0, CELL_W - 12.0, 34.0)));
            }
            unsafe { c.d2d.PopAxisAlignedClip() };
            let track = CELL_H * GRID_ROWS as f32 - 8.0;
            if total > page {
                // Barrinha de rolagem (segue a rolagem animada).
                let rows = total.div_ceil(COLS);
                let hh = (track * GRID_ROWS as f32 / rows as f32).max(18.0);
                let yy = TOP + (track - hh) * (grid_y / (rows - GRID_ROWS) as f32).clamp(0.0, 1.0);
                c.white(0.18);
                c.fill_round(sr(rect(GW - 9.0, yy, 3.0, hh)), c.s(1.5));
            }
            if show_index {
                // Índice A–Z: clique numa letra para pular até ela.
                let lh = track / LETTERS.len() as f32;
                let lx = 20.0 + CELL_W * COLS as f32 + 1.0;
                for (k, ch) in LETTERS.chars().enumerate() {
                    let r = rect(lx, TOP + k as f32 * lh, 22.0, lh);
                    let target = firsts[k];
                    if Some(ch) == current {
                        c.accent(0.9);
                        c.fill_round(sr(rect(lx + 2.0, r.top + (lh - 16.0) * 0.5, 18.0, 16.0)), c.s(8.0));
                        c.color(1.0, 1.0, 1.0, 1.0);
                    } else if target.is_some() && target == hover_letter {
                        c.white(0.95);
                    } else {
                        c.white(if target.is_some() { 0.5 } else { 0.15 });
                    }
                    text::draw(c.d2d, &c.fonts.button, c.brush, &ch.to_string(), sr(rect(lx + 2.0, r.top + (lh - 16.0) * 0.5, 18.0, 16.0)));
                    if let Some(t) = target {
                        letter_hits.push((t, r));
                    }
                }
            }
            c.white(0.42);
            text::draw(c.d2d, &c.fonts.small, c.brush, &hint, sr(rect(24.0, GH - 31.0, GW - 156.0, 18.0)));
        })?;
        let _ = first;
        self.hits = hits;
        self.letter_hits = letter_hits;
        let settled = self.grid_y == target_y && self.hl == Some(want);
        let fresh = self.opened.elapsed() < Duration::from_millis(600);
        self.dirty = fresh || pending || !settled;
        if self.opened.elapsed() < Duration::from_millis(500) {
            self.win.bg_dirty = true;
        }
        Ok(())
    }

    /// Abre o app da grade do jeito pedido.
    fn grid_open(&mut self, i: usize, how: Open, data: &mut SearchData) -> (Option<LRESULT>, bool, After) {
        let done = Some(LRESULT(0));
        let Some((Item::App { name, id }, _)) = self.items.get(i).cloned() else { return (done, false, After::None) };
        self.sel = i;
        self.dirty = true;
        let file = apps::apps_folder_path(&id).map(|p| p.to_string_lossy().into_owned());
        match how {
            Open::Normal => return self.act(i, Mod::None, data),
            Open::Admin => match file.filter(|f| apps::can_run_as_admin(f)) {
                Some(f) => {
                    log::info!("grade: abrindo {name} como administrador");
                    data.used(&id);
                    apps::launch_as_admin(&f);
                    return (done, true, After::None);
                }
                None => self.hint = Some(crate::text::trf("{} não abre como administrador (apps da Microsoft Store não deixam).", &name)),
            },
            Open::Folder => match file {
                Some(f) => {
                    apps::show_in_folder(&f);
                    return (done, true, After::None);
                }
                None => self.hint = Some(crate::text::trf("{} é da Microsoft Store e não tem um arquivo para mostrar.", &name)),
            },
        }
        (done, false, After::None)
    }

    /// Menu do botão direito (ou da tecla de menu) de um app da grade.
    fn grid_menu(&mut self, i: usize, at: Option<POINT>, data: &mut SearchData) -> (Option<LRESULT>, bool, After) {
        let done = Some(LRESULT(0));
        let Some((Item::App { name, id }, _)) = self.items.get(i).cloned() else { return (done, false, After::None) };
        self.sel = i;
        self.ensure_visible();
        self.dirty = true;
        let pinned = data.grid_pins.contains(&id);
        let file = apps::apps_folder_path(&id);
        let admin = file.as_ref().is_some_and(|f| apps::can_run_as_admin(&f.to_string_lossy()));
        // Posto pelo Vitral (programa portátil): sai da lista apagando só o nosso atalho.
        let portable = apps::portable_link_for(&id);
        // Pela tecla: o menu sai embaixo do app escolhido.
        let at = at.unwrap_or_else(|| {
            let s = self.win.scale;
            let row = (i / COLS) as f32 - (self.first / COLS) as f32;
            let mut p = POINT {
                x: ((20.0 + (i % COLS) as f32 * CELL_W + CELL_W * 0.5) * s) as i32,
                y: ((TOP + row * CELL_H + CELL_H * 0.75) * s) as i32,
            };
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(self.win.hwnd, &mut p);
            }
            p
        });
        let c = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return (done, false, After::None) };
            let gray = |on: bool| if on { MF_STRING } else { MF_STRING | MF_GRAYED };
            let _ = AppendMenuW(menu, MF_STRING, 1, &text::tw("Abrir"));
            crate::menu::set_icon(menu, 1, '\u{E8A7}');
            let _ = AppendMenuW(menu, gray(admin), 4, &text::tw("Abrir como administrador"));
            crate::menu::set_icon(menu, 4, '\u{E7EF}');
            let _ = AppendMenuW(menu, gray(file.is_some()), 5, &text::tw("Mostrar o arquivo na pasta"));
            crate::menu::set_icon(menu, 5, '\u{E838}');
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, 2, &text::tw(if pinned { "Tirar do topo da grade" } else { "Fixar no topo da grade" }));
            crate::menu::set_icon(menu, 2, '\u{E718}');
            let _ = AppendMenuW(menu, MF_STRING, 3, &text::tw("Fixar no dock"));
            crate::menu::set_icon(menu, 3, '\u{E8A0}');
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, 7, &text::tw("Adicionar um app que não está na lista…"));
            crate::menu::set_icon(menu, 7, '\u{E710}');
            if portable.is_some() {
                let _ = AppendMenuW(menu, MF_STRING, 8, &text::tw("Tirar dos apps do VitralNT"));
                crate::menu::set_icon(menu, 8, '\u{E738}');
            } else {
                let _ = AppendMenuW(menu, MF_STRING, 6, &text::tw("Desinstalar ou alterar…"));
                crate::menu::set_icon(menu, 6, '\u{E74D}');
            }
            let c = crate::menu::track(menu, TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN, at.x, at.y, self.win.hwnd);
            let _ = DestroyMenu(menu);
            c
        };
        match c {
            1 => return self.grid_open(i, Open::Normal, data),
            4 => return self.grid_open(i, Open::Admin, data),
            5 => return self.grid_open(i, Open::Folder, data),
            2 => {
                let on = data.toggle_grid_pin(&id);
                self.rebuild_keep(data);
                self.hint = Some(if on { crate::text::trf("{} fixado no topo da grade.", &name) } else { crate::text::trf("{} saiu dos fixados.", &name) });
            }
            3 => {
                self.hint = Some(crate::text::trf("{} fixado no dock.", &name));
                return (done, false, After::PinDock(apps::app_launch(&id)));
            }
            7 => return (done, true, After::AddApp),
            8 => {
                if let Some(lnk) = portable {
                    if std::fs::remove_file(&lnk).is_ok() {
                        log::info!("apps: {name} tirado dos apps do VitralNT");
                        data.apps.lock().unwrap().retain(|(_, i)| *i != id);
                        data.grid_pins.retain(|p| *p != id);
                        data.apps_changed();
                        self.rebuild_keep(data);
                        self.hint = Some(crate::text::trf("{} saiu dos apps do VitralNT (o programa continua na pasta dele).", &name));
                    }
                }
            }
            6 => {
                // As opções de desinstalar ficam nas Configurações do Windows (Aplicativos).
                shell_open("ms-settings:appsfeatures", None, None);
                return (done, true, After::None);
            }
            _ => {}
        }
        (done, false, After::None)
    }

    fn ensure_visible(&mut self) {
        // Na grade, a rolagem anda de linha em linha.
        let (step, page) = if self.grid { (COLS, COLS * GRID_ROWS) } else { (1, ROWS) };
        if self.sel < self.first {
            self.first = self.sel / step * step;
        } else if self.sel >= self.first + page {
            self.first = (self.sel / step + 1) * step - page;
        }
    }

    /// Mensagens da janela. Devolve (resposta, fechar?, depois).
    pub fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, data: &mut SearchData) -> (Option<LRESULT>, bool, After) {
        let s = self.win.scale;
        let done = Some(LRESULT(0));
        let pt = ((lp.0 & 0xffff) as i16 as f32 / s, ((lp.0 >> 16) & 0xffff) as i16 as f32 / s);
        match msg {
            WM_ACTIVATE => {
                let lost = (wp.0 & 0xffff) as u32 == WA_INACTIVE && !self.dragging && self.opened.elapsed() > Duration::from_millis(200);
                (done, lost, After::None)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = VIRTUAL_KEY(wp.0 as u16);
                let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
                let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
                self.hint = None;
                match vk {
                    VK_ESCAPE => {
                        if self.edit.text.is_empty() {
                            return (done, true, After::None);
                        }
                        self.edit.set("");
                        self.rebuild(data);
                    }
                    // Grade: Enter abre; Ctrl+Shift+Enter como administrador; Ctrl+Enter mostra o arquivo.
                    VK_RETURN if self.grid => {
                        let how = if ctrl && shift { Open::Admin } else if ctrl { Open::Folder } else { Open::Normal };
                        return self.grid_open(self.sel, how, data);
                    }
                    VK_APPS if self.grid => return self.grid_menu(self.sel, None, data),
                    VK_F10 if self.grid && shift => return self.grid_menu(self.sel, None, data),
                    VK_D if ctrl && self.grid => {
                        if let Some((Item::App { name, id }, _)) = self.items.get(self.sel).cloned() {
                            self.hint = Some(crate::text::trf("{} fixado no dock.", &name));
                            self.dirty = true;
                            return (done, false, After::PinDock(apps::app_launch(&id)));
                        }
                    }
                    VK_HOME | VK_END if self.grid && self.edit.text.is_empty() => {
                        let n = self.items.len();
                        if n > 0 {
                            self.sel = if vk == VK_HOME { 0 } else { n - 1 };
                            self.ensure_visible();
                        }
                    }
                    VK_TAB if self.grid => {
                        let n = self.items.len();
                        if n > 0 {
                            self.sel = if shift { (self.sel + n - 1) % n } else { (self.sel + 1) % n };
                            self.ensure_visible();
                        }
                    }
                    VK_LEFT | VK_RIGHT if self.grid && self.edit.text.is_empty() => {
                        let n = self.items.len();
                        if n > 0 {
                            self.sel = if vk == VK_RIGHT { (self.sel + 1).min(n - 1) } else { self.sel.saturating_sub(1) };
                            self.ensure_visible();
                        }
                    }
                    VK_DOWN | VK_UP | VK_NEXT | VK_PRIOR if self.grid => {
                        let n = self.items.len();
                        if n > 0 {
                            let page = COLS * GRID_ROWS;
                            self.sel = match vk {
                                VK_DOWN => (self.sel + COLS).min(n - 1),
                                VK_UP => self.sel.saturating_sub(COLS),
                                VK_NEXT => (self.sel + page).min(n - 1),
                                _ => self.sel.saturating_sub(page),
                            };
                            self.ensure_visible();
                        }
                    }
                    VK_DOWN | VK_UP | VK_NEXT | VK_PRIOR => {
                        let n = self.items.len();
                        if n > 0 {
                            self.sel = match vk {
                                VK_DOWN => (self.sel + 1) % n,
                                VK_UP => (self.sel + n - 1) % n,
                                VK_NEXT => (self.sel + ROWS).min(n - 1),
                                _ => self.sel.saturating_sub(ROWS),
                            };
                            self.ensure_visible();
                        }
                    }
                    VK_RETURN => {
                        let m = if alt { Mod::Alt } else if ctrl { Mod::Ctrl } else if shift { Mod::Shift } else { Mod::None };
                        return self.act(self.sel, m, data);
                    }
                    VK_P if ctrl && self.grid => {
                        if let Some((Item::App { id, .. }, _)) = self.items.get(self.sel).cloned() {
                            let on = data.toggle_grid_pin(&id);
                            self.rebuild(data);
                            self.hint = Some(if on { "Fixado no topo da grade." } else { "Tirado dos fixados." }.into());
                        }
                    }
                    VK_P | VK_T if ctrl && matches!(self.items.get(self.sel), Some((Item::Image(_), _))) => {
                        if let Some((Item::Image(i), _)) = self.items.get(self.sel).cloned() {
                            if let Some(img) = data.images.get(i) {
                                let cmd = if vk == VK_P { crate::command::Cmd::PinImage(Some(img.path.clone())) } else { crate::command::Cmd::Ocr(Some(img.path.clone())) };
                                return (Some(LRESULT(0)), true, After::Command(cmd, self.prev_fg));
                            }
                        }
                    }
                    VK_P if ctrl => {
                        if let Some((Item::Clip(i), _)) = self.items.get(self.sel).cloned() {
                            let q = search::normalize(self.edit.text.trim());
                            match clip_filter(&q).0 {
                                Some(ClipFilter::Collection(_)) => {
                                    // Usa o nome como foi digitado (sem o #).
                                    let name: String = self.edit.text.trim().trim_start_matches('#').split_whitespace().next().unwrap_or("").chars().take(30).collect();
                                    data.history.pin_in(i, &name);
                                    self.hint = Some(crate::text::trf("Guardado na coleção {}.", &name));
                                }
                                _ => {
                                    data.history.toggle_pin(i);
                                    self.hint = Some("Fixados ficam guardados mesmo depois de reiniciar o PC. Digite #nome antes para pôr numa coleção.".into());
                                }
                            }
                            self.rebuild_keep(data);
                        }
                    }
                    VK_I if ctrl => {
                        if let Some((Item::Clip(i), _)) = self.items.get(self.sel).cloned() {
                            let app = data.history.items.get(i).map(|c| c.app.clone()).unwrap_or_default();
                            if app.is_empty() {
                                self.hint = Some("Não deu para saber de qual app veio esta cópia.".into());
                            } else {
                                data.history.forget_app(&app);
                                self.rebuild_keep(data);
                                self.hint = Some(crate::text::trf("Cópias de {} não vão mais para o histórico.", &app));
                                return (Some(LRESULT(0)), false, After::IgnoreApp(app));
                            }
                        }
                    }
                    VK_DELETE if ctrl => match self.items.get(self.sel).cloned() {
                        Some((Item::Clip(i), _)) => {
                            data.history.remove(i);
                            self.rebuild_keep(data);
                        }
                        Some((Item::Prompt(i), _)) => {
                            data.prompts.remove(i);
                            self.rebuild_keep(data);
                        }
                        Some((Item::Shelf(i), _)) => {
                            data.shelf.remove(i);
                            self.rebuild_keep(data);
                        }
                        Some((Item::Image(i), _)) => {
                            let img = data.images.remove(i);
                            let _ = std::fs::remove_file(img.path);
                            self.rebuild_keep(data);
                        }
                        _ => {}
                    },
                    _ if msg == WM_SYSKEYDOWN => return (None, false, After::None),
                    _ => match self.edit.key(vk.0, self.win.hwnd) {
                        KeyResult::Changed => self.rebuild(data),
                        KeyResult::Enter => return self.act(self.sel, Mod::None, data),
                        KeyResult::Moved => {}
                        KeyResult::Ignored => return (None, false, After::None),
                    },
                }
                self.dirty = true;
                (done, false, After::None)
            }
            WM_SYSCHAR => (done, false, After::None),
            WM_CHAR => {
                let u = wp.0 as u16;
                if u < 0x20 {
                    return (done, false, After::None);
                }
                if (0xD800..0xDC00).contains(&u) {
                    self.surrogate = Some(u);
                    return (done, false, After::None);
                }
                let ch = if (0xDC00..0xE000).contains(&u) {
                    self.surrogate.take().and_then(|hi| char::decode_utf16([hi, u]).next()).and_then(|r| r.ok())
                } else {
                    char::from_u32(u as u32)
                };
                if let Some(ch) = ch {
                    if self.edit.char(ch) {
                        self.rebuild(data);
                    }
                }
                (done, false, After::None)
            }
            WM_MOUSEMOVE => {
                let before = self.mouse;
                self.mouse = Some(pt);
                let on_add = |p: (f32, f32)| in_btn(ADD_BTN, p) as u8 + 2 * in_btn(SET_BTN, p) as u8;
                if self.grid && before.map(on_add) != Some(on_add(pt)) {
                    self.dirty = true;
                }
                // Grade: o escolhido segue o mouse (só quando ele anda de verdade), e o teclado
                // continua dali.
                if self.grid && before.is_none_or(|b| (b.0 - pt.0).abs() + (b.1 - pt.1).abs() > 0.5) {
                    if let Some(i) = self.hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(i, _)| *i) {
                        self.sel = i;
                    }
                }
                // Grade: arrastar um app fixado muda o lugar dele entre os fixados.
                if self.grid {
                    if let (Some((i, p0)), None) = (self.press, self.pin_drag) {
                        let moved = (pt.0 - p0.0).abs() > 6.0 || (pt.1 - p0.1).abs() > 6.0;
                        if (wp.0 & 0x0001) != 0 && moved && self.items.get(i).is_some_and(|it| it.1 == 2) {
                            self.press = None;
                            self.pin_drag = Some(i);
                            self.sel = i;
                            unsafe {
                                SetCapture(self.win.hwnd);
                            }
                        }
                    }
                    if let Some(i) = self.pin_drag {
                        let over = self.hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(j, _)| *j);
                        if let Some(j) = over.filter(|j| *j != i && self.items.get(*j).is_some_and(|it| it.1 == 2)) {
                            let it = self.items.remove(i);
                            self.items.insert(j, it);
                            self.pin_drag = Some(j);
                        }
                        self.sel = self.pin_drag.unwrap_or(i);
                        self.dirty = true;
                        return (done, false, After::None);
                    }
                }
                // Arrastar um arquivo da prateleira para fora.
                if let Some((i, p0)) = self.press {
                    if (wp.0 & 0x0001) != 0 && ((pt.0 - p0.0).abs() > 6.0 || (pt.1 - p0.1).abs() > 6.0) {
                        self.press = None;
                        if let Some((Item::Shelf(k), _)) = self.items.get(i) {
                            if let Some(f) = data.shelf.files.get(*k).cloned() {
                                self.dragging = true;
                                crate::shelf::drag_out(&f);
                                self.dragging = false;
                                self.opened = Instant::now();
                            }
                        }
                        return (done, false, After::None);
                    }
                }
                unsafe {
                    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.win.hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut t);
                }
                self.dirty = true;
                (done, false, After::None)
            }
            0x02A3 /* WM_MOUSELEAVE */ => {
                self.mouse = None;
                self.dirty = true;
                (done, false, After::None)
            }
            WM_MOUSEWHEEL => {
                let d = ((wp.0 >> 16) & 0xffff) as i16;
                if self.grid {
                    let max = self.items.len().div_ceil(COLS).saturating_sub(GRID_ROWS) * COLS;
                    self.first = if d < 0 { (self.first + COLS).min(max) } else { self.first.saturating_sub(COLS) };
                    // O escolhido não fica para trás, fora da tela.
                    let last = (self.first + COLS * GRID_ROWS).min(self.items.len()).saturating_sub(1);
                    self.sel = self.sel.clamp(self.first, last.max(self.first));
                } else {
                    let max = self.items.len().saturating_sub(ROWS);
                    self.first = if d < 0 { (self.first + 2).min(max) } else { self.first.saturating_sub(2) };
                }
                self.dirty = true;
                (done, false, After::None)
            }
            WM_LBUTTONDOWN => {
                self.press = self.hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(i, _)| (*i, pt));
                (done, false, After::None)
            }
            0x0233 /* WM_DROPFILES */ => {
                let files = crate::shelf::dropped(wp.0);
                let n = files.len();
                data.shelf.add(files);
                self.edit.set("");
                self.rebuild(data);
                self.sel = 0;
                self.first = 0;
                self.hint = Some(format!("{n} na prateleira: arraste para onde quiser"));
                self.dirty = true;
                (done, false, After::None)
            }
            WM_LBUTTONUP => {
                self.press = None;
                if self.pin_drag.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let order: Vec<String> = self
                        .items
                        .iter()
                        .filter_map(|(it, sc)| match it {
                            Item::App { id, .. } if *sc == 2 => Some(id.clone()),
                            _ => None,
                        })
                        .collect();
                    data.reorder_grid_pins(order);
                    crate::sounds::play(crate::sounds::Sound::Drop);
                    self.hint = Some("Nova ordem dos fixados guardada.".into());
                    self.dirty = true;
                    return (done, false, After::None);
                }
                if let Some(k) = self.power_hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(k, _)| *k) {
                    if self.power_armed.is_some_and(|(a, t)| a == k && t.elapsed() < Duration::from_secs(4)) {
                        power(k);
                        return (done, true, After::None);
                    }
                    self.power_armed = Some((k, Instant::now()));
                    self.dirty = true;
                    return (done, false, After::None);
                }
                if self.grid && in_btn(ADD_BTN, pt) {
                    return (done, true, After::AddApp);
                }
                if self.grid && in_btn(SET_BTN, pt) {
                    shell_open("ms-settings:", None, None);
                    return (done, true, After::None);
                }
                if self.grid {
                    // Letra do índice: pula até o primeiro app com ela.
                    if let Some(t) = self.letter_hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(t, _)| *t) {
                        let max = self.items.len().div_ceil(COLS).saturating_sub(GRID_ROWS) * COLS;
                        self.first = (t / COLS * COLS).min(max);
                        self.sel = t;
                        self.dirty = true;
                        return (done, false, After::None);
                    }
                }
                if let Some(i) = self.hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(i, _)| *i) {
                    self.sel = i;
                    if self.grid {
                        let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
                        let how = if down(VK_CONTROL) && down(VK_SHIFT) { Open::Admin } else { Open::Normal };
                        return self.grid_open(i, how, data);
                    }
                    return self.act(i, Mod::None, data);
                }
                (done, false, After::None)
            }
            WM_RBUTTONUP if self.grid => {
                let mut p = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut p);
                }
                let Some(i) = self.hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(i, _)| *i) else {
                    // Espaço vazio da grade: só a opção de pôr um app que não está na lista.
                    let c = unsafe {
                        let Ok(menu) = CreatePopupMenu() else { return (done, false, After::None) };
                        let _ = AppendMenuW(menu, MF_STRING, 1, &text::tw("Adicionar um app que não está na lista…"));
                        crate::menu::set_icon(menu, 1, '\u{E710}');
                        let c = crate::menu::track(menu, TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN, p.x, p.y, self.win.hwnd);
                        let _ = DestroyMenu(menu);
                        c
                    };
                    return if c == 1 { (done, true, After::AddApp) } else { (done, false, After::None) };
                };
                self.grid_menu(i, Some(p), data)
            }
            WM_MOUSEACTIVATE => (Some(LRESULT(MA_ACTIVATE as isize)), false, After::None),
            _ => (None, false, After::None),
        }
    }

    pub fn rebuild_keep(&mut self, data: &SearchData) {
        let sel = self.sel;
        self.rebuild(data);
        self.sel = sel.min(self.items.len().saturating_sub(1));
        self.ensure_visible();
    }

    fn act(&mut self, i: usize, m: Mod, data: &mut SearchData) -> (Option<LRESULT>, bool, After) {
        let done = Some(LRESULT(0));
        let Some((it, _)) = self.items.get(i).cloned() else { return (done, false, After::None) };
        let hwnd = self.notify;
        let paste = |text: &str, m: Mod, prev: HWND| -> After {
            crate::textedit::copy(hwnd, text);
            if m == Mod::Ctrl || prev.is_invalid() { After::None } else { After::Paste(prev) }
        };
        let after = match it {
            Item::App { name, id } => {
                log::info!("busca: abrindo {name}");
                data.used(&id);
                apps::launch(&apps::app_launch(&id));
                After::None
            }
            Item::Project(k) => {
                let Some(p) = data.projects.lock().unwrap().get(k).map(|p| p.p.path.clone()) else { return (done, false, After::None) };
                data.used(&p.to_string_lossy());
                open_project(&p, m);
                After::None
            }
            Item::Prompt(k) => {
                let Some(t) = data.prompts.items.get(k).cloned() else { return (done, false, After::None) };
                paste(&t, m, self.prev_fg)
            }
            Item::Clip(k) => {
                let Some(t) = data.history.items.get(k).map(|c| c.text.clone()) else { return (done, false, After::None) };
                paste(&t, m, self.prev_fg)
            }
            Item::SavePrompt(t) => {
                data.prompts.add(&t);
                self.edit.set("");
                self.rebuild(data);
                self.hint = Some("Prompt guardado. Ele aparece aqui quando a busca está vazia.".into());
                return (done, false, After::None);
            }
            Item::Calc(r) => {
                crate::textedit::copy(hwnd, &calc::format(r));
                After::None
            }
            Item::Command(crate::command::Out::Copy { text, .. }) => {
                crate::textedit::copy(hwnd, &text);
                After::None
            }
            Item::Command(crate::command::Out::Run { cmd, .. }) => After::Command(cmd, self.prev_fg),
            Item::Command(crate::command::Out::Paste { text, .. }) => paste(&text, m, self.prev_fg),
            Item::Web(t) => {
                shell_open(&format!("https://www.google.com/search?q={}", vitral_core::http::encode(&t)), None, None);
                After::None
            }
            Item::Snip => {
                data.snip_at = Some(Instant::now());
                shell_open("ms-screenclip:", None, None);
                After::None
            }
            Item::Settings(_, uri) => {
                shell_open(uri, None, None);
                After::None
            }
            Item::Shelf(k) => {
                if let Some(p) = data.shelf.files.get(k).cloned() {
                    if m == Mod::Ctrl {
                        shell_open("explorer.exe", Some(&format!("/select,\"{}\"", p.display())), None);
                    } else {
                        shell_open(&p.to_string_lossy(), None, None);
                    }
                }
                After::None
            }
            Item::Image(k) => match data.images.get(k) {
                Some(img) => {
                    crate::shelf::copy_image(hwnd, img);
                    if m == Mod::Ctrl || self.prev_fg.is_invalid() { After::None } else { After::Paste(self.prev_fg) }
                }
                None => After::None,
            },
            Item::File(p) | Item::Recent(_, p) => {
                let recent = std::path::Path::new(&p).extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) && p.starts_with(std::env::var_os("APPDATA").unwrap_or_default());
                match m {
                    Mod::Ctrl => {
                        // Para um atalho recente, mostra o arquivo de verdade.
                        let target = if recent { apps::link_target(&p).map(PathBuf::from).unwrap_or(p.clone()) } else { p.clone() };
                        shell_open("explorer.exe", Some(&format!("/select,\"{}\"", target.display())), None);
                    }
                    Mod::Shift => {
                        let target = if recent { apps::link_target(&p).map(PathBuf::from).unwrap_or(p.clone()) } else { p.clone() };
                        crate::textedit::copy(hwnd, &target.to_string_lossy());
                    }
                    _ => {
                        shell_open(&p.to_string_lossy(), None, None);
                    }
                }
                After::None
            }
        };
        (done, true, after)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mod {
    None,
    Shift,
    Ctrl,
    Alt,
}

/// Botões de energia do menu Iniciar: (ícone, o que faz).
const POWER: [(&str, &str); 4] = [("\u{E72E}", "bloquear"), ("\u{E708}", "suspender"), ("\u{E777}", "reiniciar"), ("\u{E7E8}", "desligar")];

fn hover_power(m: &Option<(f32, f32)>, r: &D2D_RECT_F) -> bool {
    m.is_some_and(|(x, y)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
}

fn power(k: u8) {
    log::info!("menu Iniciar: {}", POWER[k as usize].1);
    match k {
        0 => {
            shell_open("rundll32.exe", Some("user32.dll,LockWorkStation"), None);
        }
        1 => unsafe {
            let _ = windows::Win32::System::Power::SetSuspendState(0, 0, 0);
        },
        2 => {
            shell_open("shutdown.exe", Some("/r /t 0"), None);
        }
        _ => {
            shell_open("shutdown.exe", Some("/s /t 0"), None);
        }
    }
}

const COMMANDS: &[(&str, &str, &str)] = &[
    ("Configurações do Windows", "configuracoes ajustes settings", "ms-settings:"),
    ("Wi-Fi e rede", "wifi rede internet", "ms-settings:network"),
    ("Bluetooth e dispositivos", "bluetooth fone mouse", "ms-settings:bluetooth"),
    ("Som", "som volume audio", "ms-settings:sound"),
    ("Tela e resolução", "tela monitor resolucao brilho", "ms-settings:display"),
    ("Apps instalados", "desinstalar apps programas", "ms-settings:appsfeatures"),
    ("Windows Update", "atualizar update", "ms-settings:windowsupdate"),
    ("Energia e bateria", "bateria energia", "ms-settings:powersleep"),
];

fn shell_open(target: &str, args: Option<&str>, dir: Option<&Path>) -> bool {
    let a = args.map(HSTRING::from);
    let d = dir.map(|d| HSTRING::from(d.as_os_str()));
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(target),
            a.as_ref().map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
            d.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            SW_SHOWNORMAL,
        )
    };
    (r.0 as isize) > 32
}

/// Primeiro editor instalado (VS Code, Cursor, Antigravity, Windsurf).
fn editor() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_default();
    [
        local.join("Programs\\Microsoft VS Code\\Code.exe"),
        pf.join("Microsoft VS Code\\Code.exe"),
        local.join("Programs\\cursor\\Cursor.exe"),
        local.join("Programs\\antigravity\\Antigravity.exe"),
        local.join("Programs\\Windsurf\\Windsurf.exe"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

fn wt() -> Option<PathBuf> {
    let p = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Microsoft\\WindowsApps\\wt.exe");
    p.exists().then_some(p)
}

fn open_project(p: &Path, m: Mod) {
    let q = format!("\"{}\"", p.display());
    match m {
        Mod::Ctrl => {
            shell_open(&p.to_string_lossy(), None, None);
        }
        Mod::Shift | Mod::Alt => {
            let claude = m == Mod::Alt;
            let ok = match wt() {
                Some(t) => {
                    let args = if claude { format!("-d {q} cmd /k claude") } else { format!("-d {q}") };
                    shell_open(&t.to_string_lossy(), Some(&args), Some(p))
                }
                None => false,
            };
            if !ok {
                if claude {
                    shell_open("cmd.exe", Some("/k claude"), Some(p));
                } else {
                    shell_open("powershell.exe", Some("-NoExit"), Some(p));
                }
            }
        }
        Mod::None => match editor() {
            Some(e) => {
                shell_open(&e.to_string_lossy(), Some(&q), Some(p));
            }
            None => {
                shell_open(&p.to_string_lossy(), None, None);
            }
        },
    }
}

/// Cola (Ctrl+V) na janela que estava na frente antes da busca.
pub fn send_paste() {
    send_ctrl(VK_V);
}

/// Copia (Ctrl+C) o que estiver selecionado na janela da frente.
pub fn send_copy() {
    send_ctrl(VK_C);
}

fn send_ctrl(letter: VIRTUAL_KEY) {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 } },
    };
    let inputs = [key(VK_CONTROL, false), key(letter, false), key(letter, true), key(VK_CONTROL, true)];
    // Teclas que ainda estejam apertadas (Shift, Alt do atalho) atrapalhariam o Ctrl+V.
    let mods = [VK_SHIFT, VK_MENU, VK_LWIN].map(|k| key(k, true));
    unsafe {
        SendInput(&mods, size_of::<INPUT>() as i32);
        let n = SendInput(&inputs, size_of::<INPUT>() as i32);
        log::info!("busca: Ctrl+{} ({n} teclas enviadas)", char::from(letter.0 as u8));
    }
}

// ---------- área de transferência ----------

/// Lê o texto copiado agora, respeitando quem pede para não guardar (gerenciadores de senha).
pub fn read_clipboard_text(owner: HWND) -> Option<String> {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const CF_UNICODETEXT: u32 = 13;
    unsafe {
        let fmt = |n: PCWSTR| RegisterClipboardFormatW(n);
        let exclude = fmt(w!("ExcludeClipboardContentFromMonitorProcessing"));
        let viewer_ignore = fmt(w!("Clipboard Viewer Ignore"));
        let history = fmt(w!("CanIncludeInClipboardHistory"));
        if IsClipboardFormatAvailable(exclude).is_ok() || IsClipboardFormatAvailable(viewer_ignore).is_ok() {
            return None;
        }
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() {
            return None;
        }
        // Algumas vezes outro programa ainda está com a área aberta: tenta de novo rapidinho.
        let mut opened = false;
        for _ in 0..4 {
            if OpenClipboard(Some(owner)).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        if !opened {
            return None;
        }
        let mut out = None;
        let mut allowed = true;
        if let Ok(h) = GetClipboardData(history) {
            let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
            if !p.is_null() {
                allowed = *p != 0;
                let _ = GlobalUnlock(HGLOBAL(h.0));
            }
        }
        if allowed {
            if let Ok(h) = GetClipboardData(CF_UNICODETEXT) {
                let g = HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if !p.is_null() {
                    let max = GlobalSize(g) / 2;
                    let n = (0..max).take_while(|i| *p.add(*i) != 0).count();
                    if n <= vitral_productivity::clips::MAX_TEXT {
                        out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)).replace("\r\n", "\n"));
                    }
                    let _ = GlobalUnlock(g);
                }
            }
        }
        let _ = CloseClipboard();
        out
    }
}

/// Tem imagem na área de transferência?
pub fn clipboard_has_image() -> bool {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    unsafe { IsClipboardFormatAvailable(8 /* CF_DIB */).is_ok() }
}
