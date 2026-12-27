//! Assistente do Vitral: uma barra de Vidro Líquido para perguntar qualquer coisa, por texto ou
//! pela voz. "Aqui" responde na própria barra (pelo Claude Code ou Codex instalados no PC, sem
//! chave nem custo extra); os outros destinos abrem a pergunta no Google, Gemini, ChatGPT, Claude,
//! DeepSeek, Claude Duet, ChatGPT Dots ou Muse (Meta).
//! Três modos nas Configurações: desligado (nada carregado), pelo atalho (abre com Ctrl+Alt+Espaço ou
//! outro atalho livre, e some ao clicar fora) e fixo (fica na área de trabalho, atrás das janelas, como um widget; o
//! atalho traz para a frente).
//! Teclado: Enter pergunta, Tab troca o destino, Ctrl+1…9 escolhe e pergunta, Ctrl+M liga o
//! microfone, Esc fecha.

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};
use windows_numerics::Vector2 as D2D_POINT_2F;

use vitral_glass::capture::Capture;
use vitral_glass::{Quality, ShapeRect};
use vitral_render::Gpu;

use crate::draw::{Ctx, rect};
use crate::glasswin::{GlassWin, panel_params};
use crate::sys;
use crate::text;
use crate::textedit::{KeyResult, TextEdit};

/// A resposta do "Aqui" chegou (a janela lê de `ANSWER`).
const WM_APP_ANSWER: u32 = WM_APP + 68;
const TIMER: usize = 1;

/// Modo nas Configurações: "desligado", "atalho" (padrão) ou "fixo".
pub const KEY: &str = "assistente";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Off,
    Shortcut,
    Pinned,
}

impl Mode {
    pub fn from_setting(v: Option<&str>) -> Self {
        match v {
            Some("desligado") => Mode::Off,
            Some("fixo") => Mode::Pinned,
            _ => Mode::Shortcut,
        }
    }
    pub fn next(self) -> &'static str {
        match self {
            Mode::Off => "atalho",
            Mode::Shortcut => "fixo",
            Mode::Pinned => "desligado",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Mode::Off => "Desligado",
            Mode::Shortcut => "Pelo atalho",
            Mode::Pinned => "Atalho + fixo na área de trabalho",
        }
    }
}
/// Atalhos possíveis, na ordem de preferência (o primeiro livre vale): (modificadores, tecla, nome).
pub const KEYS: [(u32, u32, &str); 4] = [
    (0x0001 | 0x0002, 0x20, "Ctrl+Alt+Espaço"),
    (0x0002 | 0x0004, 0x20, "Ctrl+Shift+Espaço"),
    (0x0008 | 0x0001, 0x20, "Win+Alt+Espaço"),
    (0x0001 | 0x0002, 'Q' as u32, "Ctrl+Alt+Q"),
];
static KEY_NOW: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Qual atalho ficou (número em `KEYS`; `usize::MAX`: nenhum).
pub fn set_key(i: usize) {
    KEY_NOW.store(i, Ordering::Relaxed);
}

/// Nome do atalho que ficou ("" se nenhum).
pub fn key_name() -> &'static str {
    KEYS.get(KEY_NOW.load(Ordering::Relaxed)).map_or("", |k| k.2)
}

/// Último destino usado (número de `TARGETS`).
pub const KEY_TARGET: &str = "assistente_destino";

/// Para onde a pergunta vai: (nome no botão, endereço, aceita a pergunta no endereço?).
/// Os que não aceitam recebem a pergunta copiada: é só colar com Ctrl+V.
pub const TARGETS: [(&str, &str, bool); 9] = [
    ("Aqui", "", true),
    ("Google", "https://www.google.com/search?q=", true),
    ("Gemini", "https://gemini.google.com/app", false),
    ("ChatGPT", "https://chatgpt.com/?q=", true),
    ("Claude", "https://claude.ai/new?q=", true),
    ("DeepSeek", "https://chat.deepseek.com/", false),
    ("Duet", "https://claude.ai/duet", false),
    ("Dots", "https://chatgpt.com/dots", false),
    ("Muse", "https://www.meta.ai/", false),
];

const W: f32 = 640.0;
const CHIP_Y: f32 = 68.0;
const CHIP_H: f32 = 30.0;
const BASE_H: f32 = 132.0;
const ANSWER_MAX: f32 = 300.0;

/// O que a janela principal precisa fazer depois de uma mensagem.
pub enum Outcome {
    /// A janela fechou (liberar a GPU e redesenhar as regiões).
    Closed,
    /// Abriu num site que não aceita a pergunta no endereço: ela foi copiada.
    Copied(&'static str),
    /// O destino escolhido mudou (guardar para a próxima vez).
    Target(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    Chip(usize),
    Mic,
    Send,
    Copy,
    Continue,
    Clear,
}

enum State {
    Idle,
    Listening,
    Thinking(Instant),
    Answer { question: String, text: String },
    Error(String),
}

struct Assistant {
    win: GlassWin,
    edit: TextEdit,
    dw: IDWriteFactory,
    wrap: IDWriteTextFormat,
    target: usize,
    state: State,
    hits: Vec<(Hit, D2D_RECT_F)>,
    mouse: Option<(f32, f32)>,
    scroll: f32,
    answer_h: f32,
    opened: Instant,
    surrogate: Option<u16>,
    dirty: bool,
    /// O microfone fez a pergunta: ao terminar de ouvir, pergunta sozinho.
    voice_send: bool,
    /// Fixo na área de trabalho (não fecha ao perder o foco).
    pinned: bool,
    /// Fixo, mas trazido para a frente agora.
    raised: bool,
}

thread_local! {
    static OPEN: RefCell<Option<Assistant>> = const { RefCell::new(None) };
}
static GEN: AtomicU64 = AtomicU64::new(1);
static ANSWER: Mutex<Option<(u64, Result<String, String>)>> = Mutex::new(None);

/// Abre a barra no monitor do mouse (fixa: no monitor principal), com o destino `target` escolhido.
pub fn open(gpu: &Gpu, prints: bool, target: usize, pinned: bool) -> windows_core::Result<()> {
    if is_open() {
        return Ok(());
    }
    let mut pt = POINT::default();
    unsafe {
        if !pinned {
            let _ = GetCursorPos(&mut pt);
        }
    }
    let hmon = unsafe { MonitorFromPoint(pt, if pinned { windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTOPRIMARY } else { MONITOR_DEFAULTTONEAREST }) };
    let m = sys::monitor_info(hmon).rcWork;
    let s = sys::monitor_scale(hmon);
    let (w, h) = ((W * s) as i32, (BASE_H * s) as i32);
    let left = m.left + ((m.right - m.left) - w) / 2;
    let top = m.top + ((m.bottom - m.top) as f32 * if pinned { 0.12 } else { 0.2 }) as i32;
    let rc = RECT { left, top, right: left + w, bottom: top + h };
    let mut params = panel_params(22.0);
    params.tint = [0.04, 0.045, 0.06, 0.66];
    params.refraction = 14.0;
    params.edge_width = 14.0;
    let mut win = GlassWin::new(gpu, rc, s, true, prints, params)?;
    let wrap = text::format(&gpu.dwrite, w!("Segoe UI"), DWRITE_FONT_WEIGHT_NORMAL, 13.5 * s, DWRITE_TEXT_ALIGNMENT_LEADING)?;
    unsafe {
        wrap.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        wrap.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
    }
    unsafe {
        if pinned {
            // Dono = a área de trabalho: fica de pé com Windows + D e sempre no fundo.
            win.set_topmost(false);
            if let Ok(desk) = FindWindowW(w!("Progman"), None) {
                SetWindowLongPtrW(win.hwnd, GWLP_HWNDPARENT, desk.0 as isize);
            }
            let _ = SetWindowPos(win.hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
        } else {
            win.show_animated(true, 0.5, 0.5);
            let _ = SetForegroundWindow(win.hwnd);
            let _ = SetFocus(Some(win.hwnd));
        }
        // A bolinha "acorda" ao abrir.
        let _ = SetTimer(Some(win.hwnd), TIMER, 33, None);
    }
    let target = target.min(TARGETS.len() - 1);
    let a = Assistant {
        win,
        edit: TextEdit::new("Pergunte qualquer coisa ou toque no microfone", false),
        dw: gpu.dwrite.clone(),
        wrap,
        target,
        state: State::Idle,
        hits: Vec::new(),
        mouse: None,
        scroll: 0.0,
        answer_h: 0.0,
        opened: Instant::now(),
        surrogate: None,
        dirty: true,
        voice_send: false,
        pinned,
        raised: false,
    };
    OPEN.with(|o| {
        if let Ok(mut g) = o.try_borrow_mut() {
            *g = Some(a);
        }
    });
    log::info!("assistente: aberto{}", if pinned { " (fixo na área de trabalho)" } else { "" });
    Ok(())
}

pub fn close() {
    let a = OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut g| g.take()));
    if let Some(a) = &a {
        if matches!(a.state, State::Listening) {
            crate::voice::stop();
        }
        unsafe {
            let _ = KillTimer(Some(a.win.hwnd), TIMER);
        }
        // Resposta que ainda vem: fica para ninguém.
        GEN.fetch_add(1, Ordering::Relaxed);
    }
    if let Some(a) = a {
        crate::fadeout::push(a.win, 0.5, 0.5);
    }
}

pub fn is_open() -> bool {
    OPEN.with(|o| o.try_borrow().map(|g| g.is_some()).unwrap_or(true))
}

/// Aberto e fixo na área de trabalho?
pub fn is_pinned() -> bool {
    OPEN.with(|o| o.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|a| a.pinned)))
}

/// Atalho com a barra fixa: traz para a frente, ou devolve ao fundo se já estava em uso.
pub fn toggle_pinned() {
    with(|a| {
        let fg = unsafe { GetForegroundWindow() };
        if a.raised && fg == a.win.hwnd {
            a.lower();
        } else {
            a.raise();
        }
    });
}

pub fn hwnd() -> Option<HWND> {
    OPEN.with(|o| o.try_borrow().ok().and_then(|g| g.as_ref().map(|a| a.win.hwnd)))
}

pub fn screen_rect() -> Option<RECT> {
    OPEN.with(|o| o.try_borrow().ok().and_then(|g| g.as_ref().map(|a| a.win.rect)))
}

pub fn dirty() -> bool {
    OPEN.with(|o| o.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|a| a.dirty)))
}

fn with(f: impl FnOnce(&mut Assistant)) {
    OPEN.with(|o| {
        if let Ok(mut g) = o.try_borrow_mut() {
            if let Some(a) = g.as_mut() {
                f(a);
            }
        }
    });
}

pub fn invalidate() {
    with(|a| a.dirty = true);
}

pub fn mark_bg_dirty() {
    with(|a| {
        // Fixa atrás das janelas: só refaz o vidro quando a área de trabalho está à vista
        // (senão um vídeo por cima faria a barra escondida se redesenhar à toa).
        if a.pinned && !a.raised && !desktop_in_front() {
            return;
        }
        a.win.bg_dirty = true;
        a.dirty = true;
    });
}

pub fn frame(gpu: &Gpu, capture: Option<&Capture>, quality: Quality) {
    let failed = OPEN.with(|o| {
        let Ok(mut g) = o.try_borrow_mut() else { return false };
        let Some(a) = g.as_mut() else { return false };
        if !a.dirty {
            return false;
        }
        match a.frame(gpu, capture, quality) {
            Ok(()) => false,
            Err(e) => {
                log::warn!("assistente: erro ao desenhar ({e})");
                true
            }
        }
    });
    if failed {
        close();
    }
}

/// Mensagens da janela. `None`: o Windows trata.
pub fn handle(msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, Vec<Outcome>) {
    let mut out = Vec::new();
    let mut want_close = false;
    let r = OPEN.with(|o| {
        let Ok(mut g) = o.try_borrow_mut() else { return None };
        let a = g.as_mut()?;
        let before = a.target;
        let (r, close) = a.handle(msg, wp, lp, &mut out);
        if a.target != before {
            out.push(Outcome::Target(a.target));
        }
        want_close = close;
        r
    });
    if want_close {
        close();
        out.push(Outcome::Closed);
    }
    (r, out)
}

/// A área de trabalho (ou nada) está em primeiro plano?
fn desktop_in_front() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return true;
    }
    matches!(crate::apps::class_name(fg).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd")
}

/// Pergunta ao Claude Code (ou Codex) do PC, numa thread; a resposta volta por WM_APP_ANSWER.
fn ask_here(question: String, notify: HWND) -> u64 {
    let id = GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let notify = notify.0 as isize;
    let today = {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
    };
    let sys = format!(
        "You are the built-in assistant of VitralNT, a desktop shell for Windows. Today is {today}. \
         Answer the user's message directly, in the same language the user wrote in, clearly and briefly \
         (usually under 150 words). Use plain text: no Markdown headings, tables or bold; short lists with \"- \" are fine. \
         You cannot browse the web, see the screen or run anything on this PC: when a question needs live or very \
         recent information (news, prices, weather, scores), say so in one short sentence and give what you know, \
         suggesting a web search. Never claim to have done something on the PC."
    );
    log::info!("assistente: pergunta aqui ({} caracteres)", question.chars().count());
    let _ = std::thread::Builder::new().name("assistente".into()).spawn(move || {
        let r = vitral_productivity::aiusage::ask(&sys, &question, 120);
        if let Err(e) = &r {
            log::warn!("assistente: {e}");
        }
        if let Ok(mut g) = ANSWER.lock() {
            *g = Some((id, r));
        }
        unsafe {
            let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_ANSWER, WPARAM(0), LPARAM(0));
        }
    });
    id
}

/// Tira enfeites de Markdown que ficariam estranhos no texto simples.
fn tidy(s: &str) -> String {
    let mut out = String::new();
    for line in s.trim().lines() {
        let l = line.trim_end();
        let l = l.trim_start_matches('#').trim_start_matches(' ');
        let l = if line.trim_start().starts_with('#') { l } else { line.trim_end() };
        out.push_str(&l.replace("**", "").replace("__", ""));
        out.push('\n');
    }
    out.trim_end().to_string()
}

fn open_url(url: &str) -> bool {
    let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 as isize > 32
}

pub(crate) fn copy_text(s: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let ok = (|| {
            EmptyClipboard().ok()?;
            let mem = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).ok()?;
            let p = GlobalLock(mem) as *mut u16;
            if p.is_null() {
                return None;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
            let _ = GlobalUnlock(mem);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).ok()?;
            Some(())
        })()
        .is_some();
        let _ = CloseClipboard();
        ok
    }
}

/// Abre a pergunta num site. Devolve o nome do site quando a pergunta foi só copiada.
fn send_to(target: usize, q: &str) -> Option<&'static str> {
    let (name, url, takes) = TARGETS[target];
    log::info!("assistente: abrindo em {name}");
    if takes {
        open_url(&format!("{url}{}", vitral_core::http::encode(q)));
        None
    } else {
        let copied = copy_text(q);
        open_url(url);
        copied.then_some(name)
    }
}

impl Assistant {
    fn animating(&self) -> bool {
        // Movimento reduzido: a bolinha, o microfone e os pontinhos ficam parados (sem redesenhar).
        !crate::appearance::reduced_motion() && (matches!(self.state, State::Listening | State::Thinking(_)) || self.opened.elapsed() < Duration::from_millis(700))
    }

    /// Fixa: vem para a frente com o foco.
    fn raise(&mut self) {
        self.raised = true;
        unsafe {
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
            let _ = SetForegroundWindow(self.win.hwnd);
            let _ = SetFocus(Some(self.win.hwnd));
        }
        self.win.bg_dirty = true;
        self.dirty = true;
    }

    /// Fixa: volta para o fundo, junto da área de trabalho.
    fn lower(&mut self) {
        if !self.raised {
            return;
        }
        self.raised = false;
        if matches!(self.state, State::Listening) {
            crate::voice::stop();
        }
        unsafe {
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        self.win.bg_dirty = true;
        self.dirty = true;
    }

    /// Fecha (pelo atalho) ou devolve ao fundo limpinha (fixa). `true`: fechar a janela.
    fn dismiss(&mut self) -> bool {
        if !self.pinned {
            return true;
        }
        self.edit.set("");
        if !matches!(self.state, State::Thinking(_)) {
            self.state = State::Idle;
        }
        self.lower();
        false
    }

    fn keep_timer(&self) {
        unsafe {
            if self.animating() {
                let _ = SetTimer(Some(self.win.hwnd), TIMER, 33, None);
            } else {
                let _ = KillTimer(Some(self.win.hwnd), TIMER);
            }
        }
    }

    /// Faz a pergunta no destino escolhido. `true`: a janela pode fechar.
    fn go(&mut self, out: &mut Vec<Outcome>) -> bool {
        let q = self.edit.text.trim().to_string();
        if q.is_empty() {
            return false;
        }
        if matches!(self.state, State::Listening) {
            crate::voice::stop();
        }
        if self.target == 0 {
            ask_here(q.clone(), self.win.hwnd);
            self.state = State::Thinking(Instant::now());
            self.scroll = 0.0;
            self.keep_timer();
            false
        } else {
            if let Some(name) = send_to(self.target, &q) {
                out.push(Outcome::Copied(name));
            }
            self.dismiss()
        }
    }

    fn toggle_mic(&mut self) {
        if matches!(self.state, State::Listening) {
            crate::voice::stop();
            return;
        }
        if crate::voice::listening() {
            return;
        }
        self.edit.set("");
        self.state = State::Listening;
        self.voice_send = true;
        crate::voice::start(self.win.hwnd);
        self.keep_timer();
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, out: &mut Vec<Outcome>) -> (Option<LRESULT>, bool) {
        let s = self.win.scale;
        let done = Some(LRESULT(0));
        let pt = ((lp.0 & 0xffff) as i16 as f32 / s, ((lp.0 >> 16) & 0xffff) as i16 as f32 / s);
        match msg {
            WM_ACTIVATE => {
                let lost = (wp.0 & 0xffff) as u32 == WA_INACTIVE && self.opened.elapsed() > Duration::from_millis(250);
                if self.pinned {
                    if lost {
                        // Fixa: perder o foco só devolve ao fundo (a resposta fica para ler depois).
                        self.lower();
                    } else if !self.raised {
                        self.raise();
                    }
                    return (done, false);
                }
                (done, lost)
            }
            WM_MOUSEACTIVATE if self.pinned => {
                self.raised = true;
                (None, false)
            }
            // Fixa e sem uso: sempre no fundo, junto da área de trabalho.
            WM_WINDOWPOSCHANGING if self.pinned && !self.raised => {
                let p = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                if p.flags.0 & SWP_NOZORDER.0 == 0 {
                    p.hwndInsertAfter = HWND_BOTTOM;
                }
                (done, false)
            }
            // O Explorer reiniciou e levou a janela junto: o Vitral abre de novo.
            WM_DESTROY if self.pinned => (None, true),
            WM_TIMER => {
                self.dirty = true;
                self.keep_timer();
                (done, false)
            }
            m if m == crate::voice::WM_APP_VOICE => {
                let h = crate::voice::heard();
                if !h.partial.is_empty() {
                    self.edit.set(&h.partial);
                }
                if let Some(r) = h.done {
                    match r {
                        Ok(t) => {
                            if !t.trim().is_empty() {
                                self.edit.set(t.trim());
                            }
                            self.state = State::Idle;
                            if std::mem::take(&mut self.voice_send) && self.go(out) {
                                return (done, true);
                            }
                        }
                        Err(e) => self.state = State::Error(e),
                    }
                    self.keep_timer();
                }
                self.dirty = true;
                (done, false)
            }
            WM_APP_ANSWER => {
                let got = ANSWER.lock().ok().and_then(|mut g| g.take());
                if let Some((id, r)) = got {
                    if id == GEN.load(Ordering::Relaxed) && matches!(self.state, State::Thinking(_)) {
                        let question = self.edit.text.trim().to_string();
                        self.state = match r {
                            Ok(t) if !t.trim().is_empty() => State::Answer { question, text: tidy(&t) },
                            Ok(_) => State::Error(vitral_core::i18n::tr("A IA não respondeu nada").into_owned()),
                            Err(e) => State::Error(e),
                        };
                        self.scroll = 0.0;
                        self.keep_timer();
                    }
                }
                self.dirty = true;
                (done, false)
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let vk = VIRTUAL_KEY(wp.0 as u16);
                let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
                let (ctrl, shift) = (down(VK_CONTROL), down(VK_SHIFT));
                self.dirty = true;
                match vk {
                    VK_ESCAPE => return (done, self.dismiss()),
                    VK_RETURN => return (done, self.go(out)),
                    VK_TAB => {
                        let n = TARGETS.len();
                        self.target = if shift { (self.target + n - 1) % n } else { (self.target + 1) % n };
                    }
                    VK_PRIOR | VK_NEXT => {
                        let step = if vk == VK_PRIOR { -120.0 } else { 120.0 };
                        self.scroll = (self.scroll + step).clamp(0.0, (self.answer_h - ANSWER_MAX).max(0.0));
                    }
                    _ if ctrl && vk.0 == 'M' as u16 => self.toggle_mic(),
                    _ if ctrl && (0x31..=0x39).contains(&vk.0) => {
                        self.target = ((vk.0 - 0x31) as usize).min(TARGETS.len() - 1);
                        return (done, self.go(out));
                    }
                    _ if msg == WM_SYSKEYDOWN => return (None, false),
                    _ => match self.edit.key(vk.0, self.win.hwnd) {
                        KeyResult::Changed => {
                            if matches!(self.state, State::Error(_)) {
                                self.state = State::Idle;
                            }
                        }
                        KeyResult::Enter => return (done, self.go(out)),
                        KeyResult::Moved => {}
                        KeyResult::Ignored => return (None, false),
                    },
                }
                (done, false)
            }
            WM_SYSCHAR => (done, false),
            WM_CHAR => {
                let u = wp.0 as u16;
                if u < 0x20 {
                    return (done, false);
                }
                if (0xD800..0xDC00).contains(&u) {
                    self.surrogate = Some(u);
                    return (done, false);
                }
                let ch = if (0xDC00..0xE000).contains(&u) {
                    self.surrogate.take().and_then(|hi| char::decode_utf16([hi, u]).next()).and_then(|r| r.ok())
                } else {
                    char::from_u32(u as u32)
                };
                if let Some(ch) = ch {
                    if self.edit.char(ch) {
                        if matches!(self.state, State::Error(_)) {
                            self.state = State::Idle;
                        }
                        self.dirty = true;
                    }
                }
                (done, false)
            }
            WM_MOUSEWHEEL => {
                let d = ((wp.0 >> 16) & 0xffff) as i16 as f32;
                self.scroll = (self.scroll - d * 0.5).clamp(0.0, (self.answer_h - ANSWER_MAX).max(0.0));
                self.dirty = true;
                (done, false)
            }
            WM_MOUSEMOVE => {
                if self.mouse.is_none() {
                    unsafe {
                        let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.win.hwnd, dwHoverTime: 0 };
                        let _ = TrackMouseEvent(&mut t);
                    }
                }
                self.mouse = Some(pt);
                self.dirty = true;
                (done, false)
            }
            0x02A3 /* WM_MOUSELEAVE */ => {
                self.mouse = None;
                self.dirty = true;
                (done, false)
            }
            WM_LBUTTONDOWN => {
                let fmt = self.win.fonts.title.clone();
                self.edit.click(pt.0 * s, pt.1 * s, false, &self.dw, &fmt, s);
                self.dirty = true;
                (done, false)
            }
            WM_LBUTTONUP => {
                let hit = self.hits.iter().find(|(_, r)| pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom).map(|(h, _)| *h);
                self.dirty = true;
                match hit {
                    Some(Hit::Chip(i)) => {
                        self.target = i;
                        if !self.edit.text.trim().is_empty() {
                            return (done, self.go(out));
                        }
                    }
                    Some(Hit::Mic) => self.toggle_mic(),
                    Some(Hit::Send) => return (done, self.go(out)),
                    Some(Hit::Copy) => {
                        if let State::Answer { text, .. } = &self.state {
                            copy_text(text);
                        }
                    }
                    Some(Hit::Continue) => {
                        if let State::Answer { question, .. } = &self.state {
                            send_to(4, &question.clone());
                            return (done, self.dismiss());
                        }
                    }
                    Some(Hit::Clear) => {
                        self.edit.set("");
                        self.state = State::Idle;
                    }
                    None => {}
                }
                (done, false)
            }
            _ => (None, false),
        }
    }

    fn frame(&mut self, gpu: &Gpu, capture: Option<&Capture>, quality: Quality) -> windows_core::Result<()> {
        self.dirty = false;
        let s = self.win.scale;
        // Altura do texto da resposta (a janela cresce com ela, até um limite).
        let text_w = W - 48.0;
        let shown: Option<(String, bool)> = match &self.state {
            State::Answer { text, .. } => Some((text.clone(), false)),
            State::Error(e) => Some((e.clone(), true)),
            _ => None,
        };
        let layout = shown.as_ref().and_then(|(t, _)| {
            let wide: Vec<u16> = t.encode_utf16().collect();
            unsafe { self.dw.CreateTextLayout(&wide, &self.wrap, text_w * s, 100_000.0).ok() }
        });
        self.answer_h = layout.as_ref().and_then(|l| {
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe { l.GetMetrics(&mut m).ok() }.map(|_| m.height / s)
        }).unwrap_or(0.0);
        let thinking = matches!(self.state, State::Thinking(_));
        let extra = match &self.state {
            State::Answer { .. } => self.answer_h.min(ANSWER_MAX) + 62.0,
            State::Error(_) => self.answer_h.min(ANSWER_MAX) + 28.0,
            State::Thinking(_) => 44.0,
            _ => 0.0,
        };
        let ph = BASE_H + extra;
        let mut rc = self.win.rect;
        rc.bottom = rc.top + (ph * s) as i32;
        self.win.move_to(gpu, rc)?;
        let (w, h) = self.win.size_px();
        let shape = ShapeRect { x: 0.0, y: 0.0, w, h };
        let cursor = self.mouse.map(|(x, y)| (x * s, y * s));
        let hover = self.mouse.and_then(|(x, y)| self.hits.iter().find(|(_, r)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|(h, _)| *h));
        let reduced = crate::appearance::reduced_motion();
        let t = if reduced { 0.7 } else { self.opened.elapsed().as_secs_f32() };
        let listening = matches!(self.state, State::Listening);
        let think_t = match &self.state {
            State::Thinking(at) => Some(if reduced { 0.0 } else { at.elapsed().as_secs_f32() }),
            _ => None,
        };
        let is_answer = matches!(self.state, State::Answer { .. });
        let is_error = matches!(self.state, State::Error(_));
        let target = self.target;
        let (pinned, raised) = (self.pinned, self.raised);
        let scroll = self.scroll;
        let answer_h = self.answer_h;
        let dw = self.dw.clone();
        let edit = &mut self.edit;
        let mut hits = Vec::new();
        self.win.draw(gpu, capture, quality, shape, cursor, |c| {
            let sr = |r: D2D_RECT_F| D2D_RECT_F { left: c.s(r.left), top: c.s(r.top), right: c.s(r.right), bottom: c.s(r.bottom) };
            unsafe {
                c.d2d.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            }
            // Bolinha viva: respira ao abrir, pulsa ouvindo, gira pensando.
            orb(c, 38.0, 34.0, t, listening, think_t);
            // Caixa da pergunta.
            edit.draw(c, &dw, &c.fonts.title, sr(rect(66.0, 16.0, W - 66.0 - 100.0, 36.0)), true, false);
            // Microfone.
            let mic = rect(W - 92.0, 16.0, 36.0, 36.0);
            if listening {
                let p = 0.5 + 0.5 * (t * 5.0).sin();
                c.color(0.95, 0.27, 0.32, 0.35 + 0.25 * p);
                c.fill_round(sr(rect(mic.left - 3.0 * p, mic.top - 3.0 * p, 36.0 + 6.0 * p, 36.0 + 6.0 * p)), c.s(21.0));
                c.color(0.95, 0.27, 0.32, 0.95);
            } else {
                c.white(if hover == Some(Hit::Mic) { 0.18 } else { 0.1 });
            }
            c.fill_round(sr(mic), c.s(18.0));
            c.white(0.95);
            text::draw(c.d2d, &c.fonts.icon_big, c.brush, text::glyph::MIC, sr(mic));
            hits.push((Hit::Mic, mic));
            // Enviar.
            let send = rect(W - 50.0, 16.0, 36.0, 36.0);
            c.accent(if hover == Some(Hit::Send) { 1.0 } else { 0.85 });
            c.fill_round(sr(send), c.s(18.0));
            c.color(1.0, 1.0, 1.0, 1.0);
            text::draw(c.d2d, &c.fonts.icon, c.brush, "\u{E724}", sr(send));
            hits.push((Hit::Send, send));
            // Destinos.
            let n = TARGETS.len() as f32;
            let gap = 5.0;
            let cw = (W - 28.0 - gap * (n - 1.0)) / n;
            for (i, (name, _, _)) in TARGETS.iter().enumerate() {
                let r = rect(14.0 + i as f32 * (cw + gap), CHIP_Y, cw, CHIP_H);
                if i == target {
                    c.accent(0.9);
                } else {
                    c.white(if hover == Some(Hit::Chip(i)) { 0.16 } else { 0.08 });
                }
                c.fill_round(sr(r), c.s(15.0));
                if i == target {
                    c.color(1.0, 1.0, 1.0, 1.0);
                } else {
                    c.white(0.85);
                }
                text::draw(c.d2d, &c.fonts.button, c.brush, name, sr(r));
                hits.push((Hit::Chip(i), r));
            }
            let mut y = CHIP_Y + CHIP_H + 10.0;
            // Pensando: três pontinhos em onda.
            if let Some(tt) = think_t {
                for k in 0..3 {
                    let a = 0.35 + 0.65 * (0.5 + 0.5 * (tt * 6.0 - k as f32 * 0.8).sin());
                    c.accent(a);
                    let d = 7.0;
                    c.fill_round(sr(rect(24.0 + k as f32 * 14.0, y + 12.0, d, d)), c.s(3.5));
                }
                c.white(0.6);
                text::draw(c.d2d, &c.fonts.body, c.brush, "Pensando…", sr(rect(72.0, y + 4.0, 300.0, 22.0)));
                y += 44.0;
            }
            // Resposta (ou erro), com rolagem.
            if let Some(l) = &layout {
                c.white(0.1);
                c.fill_round(sr(rect(16.0, y - 4.0, W - 32.0, 1.0)), 0.0);
                let vis = answer_h.min(ANSWER_MAX);
                let clip = sr(rect(24.0, y + 4.0, text_w, vis));
                unsafe {
                    c.d2d.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                    if is_error {
                        c.color(1.0, 0.62, 0.5, 0.95);
                    } else {
                        c.white(0.92);
                    }
                    c.d2d.DrawTextLayout(D2D_POINT_2F { x: c.s(24.0), y: c.s(y + 4.0 - scroll) }, l, c.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
                    c.d2d.PopAxisAlignedClip();
                }
                if answer_h > ANSWER_MAX {
                    // Barrinha de rolagem.
                    let frac = ANSWER_MAX / answer_h;
                    let pos = scroll / (answer_h - ANSWER_MAX);
                    c.white(0.25);
                    c.fill_round(sr(rect(W - 14.0, y + 4.0 + pos * vis * (1.0 - frac), 3.0, vis * frac)), c.s(1.5));
                }
                y += vis + 10.0;
                if is_answer {
                    let mut x = 20.0;
                    for (hit, icon, label) in [(Hit::Copy, "\u{E8C8}", "Copiar"), (Hit::Continue, "\u{E8A7}", "Continuar no Claude"), (Hit::Clear, "\u{E710}", "Nova pergunta")] {
                        let bw = 34.0 + label.chars().count() as f32 * 6.6;
                        let r = rect(x, y + 2.0, bw, 30.0);
                        c.white(if hover == Some(hit) { 0.18 } else { 0.09 });
                        c.fill_round(sr(r), c.s(15.0));
                        c.white(0.9);
                        text::draw(c.d2d, &c.fonts.icon, c.brush, icon, sr(rect(x + 6.0, y + 2.0, 22.0, 30.0)));
                        text::draw(c.d2d, &c.fonts.button, c.brush, label, sr(rect(x + 24.0, y + 2.0, bw - 28.0, 30.0)));
                        hits.push((hit, r));
                        x += bw + 8.0;
                    }
                    y += 42.0;
                }
            }
            // Dica do teclado.
            c.white(0.4);
            let hint = if listening {
                vitral_core::i18n::tr("Ouvindo… fale e espere um instante (clique no microfone para parar)").into_owned()
            } else if pinned && !raised && !key_name().is_empty() {
                text::trf("Clique para perguntar · {} traz para a frente", key_name())
            } else if pinned && !raised {
                vitral_core::i18n::tr("Clique para perguntar").into_owned()
            } else {
                vitral_core::i18n::tr("Enter pergunta · Tab troca o destino · Ctrl+M microfone · Esc fecha").into_owned()
            };
            text::draw(c.d2d, &c.fonts.small, c.brush, &hint, sr(rect(20.0, y, W - 40.0, 20.0)));
        })?;
        self.hits = hits;
        if thinking || listening {
            self.keep_timer();
        }
        Ok(())
    }
}

/// A bolinha do assistente: camadas de cor que se mexem devagar (só enquanto algo acontece).
fn orb(c: &Ctx, cx: f32, cy: f32, t: f32, listening: bool, think: Option<f32>) {
    let (ar, ag, ab) = crate::appearance::accent();
    let wake = (t / 0.7).min(1.0);
    let base = 15.0 * (0.85 + 0.15 * wake);
    let amp = if listening { 0.16 } else if think.is_some() { 0.08 } else { 0.04 * (1.0 - wake) };
    let speed = if listening { 6.0 } else { 3.0 };
    let ell = |x: f32, y: f32, r: f32| D2D1_ELLIPSE { point: D2D_POINT_2F { x: c.s(x), y: c.s(y) }, radiusX: c.s(r), radiusY: c.s(r) };
    unsafe {
        // Brilho em volta.
        c.color(ar, ag, ab, 0.18 + if listening { 0.12 * (t * speed).sin().abs() } else { 0.0 });
        c.d2d.FillEllipse(&ell(cx, cy, base * (1.35 + amp * (t * speed).sin())), c.brush);
        // Corpo: azul do destaque misturado com violeta e ciano.
        let layers = [(ar, ag, ab, 1.0f32, 0.0f32), (0.62, 0.36, 1.0, 0.75, 2.1), (0.2, 0.85, 0.95, 0.55, 4.2)];
        for (k, (r, g, b, size, ph)) in layers.into_iter().enumerate() {
            let wob = amp * (t * speed + ph).sin();
            let (dx, dy) = ((t * 1.7 + ph).cos() * 3.0 * (k as f32) * 0.5, (t * 1.3 + ph).sin() * 3.0 * (k as f32) * 0.5);
            c.color(r, g, b, 0.85);
            c.d2d.FillEllipse(&ell(cx + dx * wake, cy + dy * wake, base * size * (1.0 + wob)), c.brush);
        }
        // Reflexo no alto, como uma gota de vidro.
        c.color(1.0, 1.0, 1.0, 0.55);
        c.d2d.FillEllipse(&D2D1_ELLIPSE { point: D2D_POINT_2F { x: c.s(cx - 4.5), y: c.s(cy - 6.0) }, radiusX: c.s(5.0), radiusY: c.s(3.2) }, c.brush);
        // Pensando: um pontinho dá voltas.
        if let Some(tt) = think {
            let a = tt * 4.0;
            c.color(1.0, 1.0, 1.0, 0.9);
            c.d2d.FillEllipse(&ell(cx + a.cos() * base * 1.25, cy + a.sin() * base * 1.25, 2.4), c.brush);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tidy_removes_markdown() {
        assert_eq!(tidy("## Título\n**negrito** e texto"), "Título\nnegrito e texto");
        assert_eq!(tidy("  - item\n"), "- item");
    }

    #[test]
    fn targets_are_https() {
        for (_, url, _) in TARGETS.iter().skip(1) {
            assert!(url.starts_with("https://"));
        }
    }
}
