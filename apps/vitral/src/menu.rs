//! Menu próprio do Vitral, em vidro, no lugar do menu cinza do Windows.
//!
//! Os menus continuam sendo montados com `AppendMenuW` (o Windows guarda os textos, as
//! marcas e os submenus); aqui eles são lidos e mostrados com o mesmo vidro da ilha, com
//! realce na cor de destaque, atalhos à direita, submenus que abrem ao parar o mouse e
//! navegação pelo teclado. Se algo falhar, cai no menu do Windows (nunca fica sem menu).
//! As janelas só existem enquanto o menu está aberto: fechado, não gasta nada.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP;
use windows::Win32::Graphics::DirectWrite::{DWRITE_MEASURING_MODE_NATURAL, DWRITE_TEXT_METRICS, IDWriteTextFormat};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, PWSTR, w};

use vitral_glass::ShapeRect;

use crate::draw::{self, Ctx};
use crate::glasswin::{GlassWin, panel_params};
use crate::text::{Fonts, glyph};

const CLASS_NAME: PCWSTR = w!("VitralNTMenu");

/// Medidas em pixels lógicos (multiplicadas pela escala do monitor).
const PAD: f32 = 6.0;
const ROW: f32 = 30.0;
const SEP: f32 = 9.0;
const CHECK_COL: f32 = 28.0;
const ARROW_COL: f32 = 24.0;
const ACCEL_GAP: f32 = 30.0;
const MIN_W: f32 = 190.0;
const MAX_W: f32 = 560.0;
const RADIUS: f32 = 13.0;
/// Tempo parado em cima de um item com submenu até ele abrir (ou fechar o outro).
const HOVER_DELAY: Duration = Duration::from_millis(220);
const OPEN_ANIM: Duration = Duration::from_millis(210);
/// Glifo da lixeira: o item de apagar ganha o tom de perigo.
const TRASH: char = '\u{E74D}';

#[derive(Clone, Default)]
struct Entry {
    id: u32,
    text: String,
    accel: String,
    checked: bool,
    radio: bool,
    disabled: bool,
    separator: bool,
    /// Ícone (glifo da Segoe MDL2 Assets), posto com `set_icon`.
    icon: Option<char>,
    sub: Option<Vec<Entry>>,
}

impl Entry {
    fn selectable(&self) -> bool {
        !self.separator && !self.disabled
    }
}

/// Tira o "&" das teclas de acesso ("&&" vira "&").
fn strip_mnemonic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                out.push('&');
                chars.next();
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Lê os itens de um menu do Windows (com os submenus).
unsafe fn read(menu: HMENU, depth: u32) -> Vec<Entry> {
    let mut out = Vec::new();
    if depth > 6 {
        return out;
    }
    unsafe {
        let n = GetMenuItemCount(Some(menu)).max(0);
        for i in 0..n as u32 {
            let mut buf = [0u16; 512];
            let mut mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING | MIIM_DATA,
                dwTypeData: PWSTR(buf.as_mut_ptr()),
                cch: (buf.len() - 1) as u32,
                ..Default::default()
            };
            if GetMenuItemInfoW(menu, i, true, &mut mii).is_err() {
                continue;
            }
            let len = (mii.cch as usize).min(buf.len() - 1);
            let raw = String::from_utf16_lossy(&buf[..len]);
            let (text, accel) = match raw.split_once('\t') {
                Some((t, a)) => (t.to_string(), a.to_string()),
                None => (raw, String::new()),
            };
            let separator = mii.fType.0 & MFT_SEPARATOR.0 != 0;
            let sub = if mii.hSubMenu.is_invalid() { None } else { Some(read(mii.hSubMenu, depth + 1)) };
            out.push(Entry {
                id: mii.wID,
                text: strip_mnemonic(&text),
                accel,
                checked: mii.fState.0 & MFS_CHECKED.0 != 0,
                radio: mii.fType.0 & MFT_RADIOCHECK.0 != 0,
                disabled: mii.fState.0 & MFS_DISABLED.0 != 0,
                separator,
                icon: char::from_u32(mii.dwItemData as u32).filter(|c| ('\u{E000}'..='\u{F8FF}').contains(c)),
                sub,
            });
        }
    }
    // Sem separadores no começo, no fim ou repetidos.
    let mut clean: Vec<Entry> = Vec::with_capacity(out.len());
    for e in out {
        if e.separator && clean.last().is_none_or(|l| l.separator) {
            continue;
        }
        clean.push(e);
    }
    while clean.last().is_some_and(|l| l.separator) {
        clean.pop();
    }
    clean
}

/// Põe um ícone (glifo da Segoe MDL2 Assets) no item `id` do menu. O menu do Windows
/// (usado só se o de vidro falhar) ignora.
pub fn set_icon(menu: HMENU, id: usize, glyph: char) {
    let mii = MENUITEMINFOW { cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_DATA, dwItemData: glyph as usize, ..Default::default() };
    unsafe {
        let _ = SetMenuItemInfoW(menu, id as u32, false, &mii);
    }
}

/// O que o menu precisa da ilha para desenhar (lido de novo a cada quadro, porque a
/// ilha pode trocar a captura enquanto o menu está aberto).
pub struct Env<'a> {
    pub gpu: &'a vitral_render::Gpu,
    pub capture: Option<&'a vitral_glass::capture::Capture>,
    pub quality: vitral_glass::Quality,
    pub prints: bool,
}

fn text_width(dw: &windows::Win32::Graphics::DirectWrite::IDWriteFactory, fmt: &IDWriteTextFormat, s: &str) -> f32 {
    let wide: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        dw.CreateTextLayout(&wide, fmt, 8000.0, 200.0)
            .and_then(|l| {
                let mut m = DWRITE_TEXT_METRICS::default();
                l.GetMetrics(&mut m).map(|_| m.widthIncludingTrailingWhitespace)
            })
            .unwrap_or(s.chars().count() as f32 * 7.0)
    }
}

/// Uma janela do menu (a principal ou um submenu).
struct Level {
    win: GlassWin,
    items: Vec<Entry>,
    /// Topo e altura de cada linha, em pixels da janela.
    rows: Vec<(f32, f32)>,
    w: f32,
    h: f32,
    hover: Option<usize>,
    /// Item do nível anterior que abriu este.
    parent: Option<usize>,
    opened: Instant,
    /// Abre para cima (cresce de baixo para cima na animação).
    up: bool,
    dirty: bool,
    /// Realce que desliza de uma linha para a outra: (topo, altura, força).
    glow: Option<(f32, f32, f32)>,
    glow_moving: bool,
    drawn: Instant,
}

impl Level {
    fn contains(&self, p: POINT) -> bool {
        let r = self.win.rect;
        p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
    }

    fn row_at(&self, p: POINT) -> Option<usize> {
        if !self.contains(p) {
            return None;
        }
        let y = (p.y - self.win.rect.top) as f32;
        self.rows.iter().position(|(t, h)| y >= *t && y < t + h)
    }

    fn animating(&self) -> bool {
        self.opened.elapsed() < OPEN_ANIM && !crate::appearance::reduced_motion()
    }

    fn draw(&mut self, env: &Env) -> windows_core::Result<()> {
        let s = self.win.scale;
        let t = (self.opened.elapsed().as_secs_f32() / OPEN_ANIM.as_secs_f32()).min(1.0);
        // Movimento reduzido: aparece já pronto.
        let e = if crate::appearance::reduced_motion() { 1.0 } else { 1.0 - (1.0 - t).powi(3) };
        let f = 0.88 + 0.12 * e;
        let dt = self.drawn.elapsed().as_secs_f32().min(0.05);
        self.drawn = Instant::now();
        let want = self.hover.filter(|i| self.items.get(*i).is_some_and(Entry::selectable)).map(|i| self.rows[i]);
        let still = crate::appearance::reduced_motion();
        self.glow_moving = false;
        self.glow = match (self.glow, want) {
            // Aparece já na linha certa; depois disso, desliza.
            (None, Some((y, h))) => {
                self.glow_moving = !still;
                Some((y, h, if still { 1.0 } else { 0.35 }))
            }
            (Some((y, h, a)), Some((ty, th))) => {
                let k = if still { 1.0 } else { 1.0 - (-dt * 28.0).exp() };
                let next = (y + (ty - y) * k, h + (th - h) * k, a + (1.0 - a) * k);
                if (next.0 - ty).abs() < 0.3 && next.2 > 0.99 {
                    Some((ty, th, 1.0))
                } else {
                    self.glow_moving = true;
                    Some(next)
                }
            }
            (Some((y, h, a)), None) => {
                let a = if still { 0.0 } else { a * (-dt * 16.0).exp() };
                self.glow_moving = a > 0.01;
                (a > 0.01).then_some((y, h, a))
            }
            (None, None) => None,
        };
        let h = (self.h * f).round().max(1.0);
        let shape = ShapeRect { x: 0.0, y: if self.up { self.h - h } else { 0.0 }, w: self.w, h };
        let (items, rows, glow, w) = (&self.items, &self.rows, self.glow, self.w);
        let secs = if still { 60.0 } else { self.opened.elapsed().as_secs_f32() };
        let up = self.up;
        let alpha = e;
        self.win.draw(env.gpu, env.capture, env.quality, shape, None, |c| {
            let c = Ctx { alpha, ..*c };
            paint(&c, items, rows, glow, w, s, secs, up);
        })?;
        self.dirty = self.animating() || self.glow_moving;
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn paint(c: &Ctx, items: &[Entry], rows: &[(f32, f32)], glow: Option<(f32, f32, f32)>, w: f32, s: f32, secs: f32, up: bool) {
    let f = c.fonts;
    if let Some((y, h, a)) = glow {
        let r = draw::rect(PAD * s, y, w - PAD * 2.0 * s, h);
        c.accent(0.92 * a);
        c.fill_round(r, 8.0 * s);
        // Luz fina no alto do realce, como vidro.
        c.color(1.0, 1.0, 1.0, 0.16 * a);
        let line = windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: draw::rect(r.left + 0.5, r.top + 0.5, r.right - r.left - 1.0, h - 1.0), radiusX: 8.0 * s, radiusY: 8.0 * s };
        unsafe { c.d2d.DrawRoundedRectangle(&line, c.brush, s.max(1.0), None) };
    }
    let n = items.len();
    let whole = c;
    for (i, (e, (top, h))) in items.iter().zip(rows).enumerate() {
        // Entrada: as linhas chegam uma atrás da outra, a partir de onde o menu nasceu.
        let order = (if up { n - 1 - i } else { i }).min(14) as f32;
        let t = ((secs - order * 0.009) / 0.15).clamp(0.0, 1.0);
        let k = 1.0 - (1.0 - t).powi(3);
        let shift = (1.0 - k) * 7.0 * s * if up { 1.0 } else { -1.0 };
        let c = &Ctx { alpha: whole.alpha * k, ..*whole };
        if e.separator {
            c.white(0.11);
            let y = (top + h * 0.5).floor();
            unsafe { c.d2d.FillRectangle(&draw::rect(PAD * 2.0 * s, y, w - PAD * 4.0 * s, s.max(1.0)), c.brush) };
            continue;
        }
        let top = &(*top + shift);
        let row = draw::rect(PAD * s, *top, w - PAD * 2.0 * s, *h);
        // Texto branco quando o realce está em cima da linha.
        let lit = glow.is_some_and(|(y, gh, a)| a > 0.5 && (y + gh * 0.5 - rows[i].0 - h * 0.5).abs() < h * 0.5);
        let danger = e.icon == Some(TRASH) && !e.disabled && !lit;
        let ink = |a: f32| {
            if danger {
                let (r, g, b) = crate::appearance::DANGER;
                c.color(r, g, b, a);
            } else if lit {
                c.color(1.0, 1.0, 1.0, a);
            } else {
                c.white(a);
            }
        };
        let base = if e.disabled { 0.35 } else { 0.95 };
        let x0 = row.left;
        if let (Some(g), false) = (e.icon, e.checked) {
            ink(base * 0.85);
            text_at(c, &f.icon, &g.to_string(), draw::rect(x0, *top, CHECK_COL * s, *h));
        }
        if e.checked {
            ink(base);
            if e.radio {
                let cx = x0 + CHECK_COL * s * 0.5;
                let cy = top + h * 0.5;
                let r = 3.5 * s;
                c.fill_round(D2D_RECT_F { left: cx - r, top: cy - r, right: cx + r, bottom: cy + r }, r);
            } else {
                text_at(c, &f.icon, glyph::CHECK, draw::rect(x0, *top, CHECK_COL * s, *h));
            }
        }
        let right_col = if e.sub.is_some() { ARROW_COL } else { PAD + 4.0 } * s;
        let text_left = x0 + CHECK_COL * s;
        let text_right = row.right - right_col;
        if !e.accel.is_empty() {
            ink(base * 0.55);
            text_at(c, &f.body_right, &e.accel, D2D_RECT_F { left: text_left, top: *top, right: text_right, bottom: top + h });
            ink(base);
            text_at(c, &f.body, &e.text, D2D_RECT_F { left: text_left, top: *top, right: text_right, bottom: top + h });
        } else {
            ink(base);
            text_at(c, &f.body, &e.text, D2D_RECT_F { left: text_left, top: *top, right: text_right, bottom: top + h });
        }
        if e.sub.is_some() {
            ink(base * 0.7);
            text_at(c, &f.small_icon, glyph::RIGHT, D2D_RECT_F { left: row.right - ARROW_COL * s, top: *top, right: row.right - 4.0 * s, bottom: top + h });
        }
    }
}

fn text_at(c: &Ctx, fmt: &IDWriteTextFormat, s: &str, r: D2D_RECT_F) {
    let wide: Vec<u16> = s.encode_utf16().collect();
    unsafe { c.d2d.DrawText(&wide, fmt, &r, c.brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL) };
}

/// Mede o menu: largura, altura e linhas (pixels).
fn layout(dw: &windows::Win32::Graphics::DirectWrite::IDWriteFactory, items: &[Entry], fonts: &Fonts, s: f32) -> (f32, f32, Vec<(f32, f32)>) {
    let mut widest: f32 = 0.0;
    let mut rows = Vec::with_capacity(items.len());
    let mut y = PAD * s;
    for e in items {
        let h = if e.separator { SEP } else { ROW } * s;
        rows.push((y, h));
        y += h;
        if e.separator {
            continue;
        }
        let mut wd = CHECK_COL * s + text_width(dw, &fonts.body, &e.text);
        if !e.accel.is_empty() {
            wd += ACCEL_GAP * s + text_width(dw, &fonts.body, &e.accel);
        }
        wd += if e.sub.is_some() { ARROW_COL } else { PAD + 4.0 } * s;
        widest = widest.max(wd);
    }
    let w = (widest + PAD * 2.0 * s).clamp(MIN_W * s, MAX_W * s).ceil();
    (w, (y + PAD * s).ceil(), rows)
}

fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_PAINT => {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(Some(hwnd), None);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

struct Tracker {
    levels: Vec<Level>,
    /// Submenu esperando o tempo de abrir/fechar: (nível, item, desde quando).
    pending: Option<(usize, Option<usize>, Instant)>,
    pressed_inside: bool,
    started: Instant,
}

/// Ao fechar, os níveis do menu somem esmaecendo (o compositor anima; destruídos no fim).
impl Drop for Tracker {
    fn drop(&mut self) {
        for l in self.levels.drain(..).rev() {
            crate::fadeout::push(l.win, 0.5, if l.up { 1.0 } else { 0.0 });
        }
    }
}

impl Tracker {
    /// Fecha os submenus além dos `keep` primeiros níveis, com a animação de saída.
    fn cut(&mut self, keep: usize) {
        while self.levels.len() > keep.max(1) {
            if let Some(l) = self.levels.pop() {
                crate::fadeout::push(l.win, 0.0, if l.up { 1.0 } else { 0.0 });
            }
        }
    }

    fn open_level(&mut self, env: &Env, items: Vec<Entry>, anchor: RECT, flags: TRACK_POPUP_MENU_FLAGS, parent: Option<usize>, sub: bool) -> windows_core::Result<()> {
        let pt = POINT { x: anchor.left, y: anchor.top };
        let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let s = crate::sys::monitor_scale(hmon);
        let work = crate::sys::monitor_info(hmon).rcWork;
        let fonts = Fonts::new(&env.gpu.dwrite, s)?;
        let (w, h, rows) = layout(&env.gpu.dwrite, &items, &fonts, s);
        let (wi, hi) = (w as i32, h as i32);
        let (mut x, mut y, mut up);
        if sub {
            // Submenu ao lado do item, alinhado com ele (vai para a esquerda se faltar espaço).
            x = anchor.right - (4.0 * s) as i32;
            if x + wi > work.right {
                x = anchor.left - wi + (4.0 * s) as i32;
            }
            y = anchor.top - (PAD * s) as i32;
            up = false;
            if y + hi > work.bottom {
                y = (anchor.bottom + (PAD * s) as i32 - hi).max(work.top);
                up = true;
            }
        } else {
            let (ax, ay) = (anchor.left, anchor.top);
            x = if flags.0 & TPM_CENTERALIGN.0 != 0 {
                ax - wi / 2
            } else if flags.0 & TPM_RIGHTALIGN.0 != 0 {
                ax - wi
            } else {
                ax
            };
            up = flags.0 & TPM_BOTTOMALIGN.0 != 0;
            y = if up {
                ay - hi
            } else if flags.0 & TPM_VCENTERALIGN.0 != 0 {
                ay - hi / 2
            } else {
                ay
            };
            if !up && y + hi > work.bottom {
                y = ay - hi;
                up = true;
            }
            if up && y < work.top {
                y = ay;
                up = false;
            }
        }
        x = x.clamp(work.left, (work.right - wi).max(work.left));
        y = y.clamp(work.top, (work.bottom - hi).max(work.top));
        let rect = RECT { left: x, top: y, right: x + wi, bottom: y + hi };
        let mut params = panel_params(RADIUS);
        params.tint[3] = 0.74;
        params.body_alpha = 0.95;
        let win = GlassWin::new_class(CLASS_NAME, env.gpu, rect, s, false, env.prints, params)?;
        win.show(false);
        self.levels.push(Level { win, items, rows, w, h, hover: None, parent, opened: Instant::now(), up, dirty: true, glow: None, glow_moving: false, drawn: Instant::now() });
        Ok(())
    }

    fn deepest(&self) -> usize {
        self.levels.len() - 1
    }

    /// Abre o submenu do item `idx` do nível `lv` (fecha os mais fundos antes).
    fn open_sub(&mut self, env: &Env, lv: usize, idx: usize) {
        self.cut(lv + 1);
        let Some(items) = self.levels[lv].items.get(idx).and_then(|e| e.sub.clone()) else { return };
        if items.is_empty() {
            return;
        }
        let l = &self.levels[lv];
        let (top, h) = l.rows[idx];
        let r = l.win.rect;
        let anchor = RECT { left: r.left, top: r.top + top as i32, right: r.right, bottom: r.top + (top + h) as i32 };
        if let Err(e) = self.open_level(env, items, anchor, TRACK_POPUP_MENU_FLAGS(0), Some(idx), true) {
            log::warn!("menu: submenu não abriu ({e})");
        }
    }

    fn set_hover(&mut self, lv: usize, idx: Option<usize>) {
        let l = &mut self.levels[lv];
        if l.hover != idx {
            l.hover = idx;
            l.dirty = true;
        }
    }

    fn mouse_move(&mut self, p: POINT) {
        let Some(lv) = (0..self.levels.len()).rev().find(|i| self.levels[*i].contains(p)) else {
            // Fora do menu: só o nível mais fundo perde o realce (os pais mantêm o caminho).
            let d = self.deepest();
            self.set_hover(d, None);
            self.pending = None;
            return;
        };
        let idx = self.levels[lv].row_at(p).filter(|i| !self.levels[lv].items[*i].separator);
        self.set_hover(lv, idx);
        // Os pais deste nível continuam realçados no item que o abriu.
        for k in (1..=lv).rev() {
            let parent = self.levels[k].parent;
            self.set_hover(k - 1, parent);
        }
        let child_parent = self.levels.get(lv + 1).and_then(|c| c.parent);
        if child_parent.is_some() && child_parent == idx {
            self.pending = None;
            return;
        }
        let wants = idx.filter(|i| self.levels[lv].items[*i].sub.is_some() && !self.levels[lv].items[*i].disabled);
        if wants.is_some() || lv < self.deepest() {
            if self.pending.map(|(l, i, _)| (l, i)) != Some((lv, idx)) {
                self.pending = Some((lv, idx, Instant::now()));
            }
        } else {
            self.pending = None;
        }
    }

    fn fire_pending(&mut self, env: &Env) {
        let Some((lv, idx, since)) = self.pending else { return };
        if since.elapsed() < HOVER_DELAY || lv >= self.levels.len() {
            return;
        }
        self.pending = None;
        match idx.filter(|i| self.levels[lv].items[*i].sub.is_some() && !self.levels[lv].items[*i].disabled) {
            Some(i) => self.open_sub(env, lv, i),
            None => self.cut(lv + 1),
        }
    }

    /// Escolhe o item realçado do nível `lv`: devolve o comando (ou abre o submenu).
    fn activate(&mut self, env: &Env, lv: usize) -> Option<u32> {
        let idx = self.levels[lv].hover?;
        let e = &self.levels[lv].items[idx];
        if !e.selectable() {
            return None;
        }
        if e.sub.is_some() {
            if self.levels.get(lv + 1).and_then(|c| c.parent) != Some(idx) {
                self.open_sub(env, lv, idx);
            }
            if let Some(child) = self.levels.get_mut(lv + 1) {
                if child.hover.is_none() {
                    child.hover = child.items.iter().position(Entry::selectable);
                    child.dirty = true;
                }
            }
            return None;
        }
        Some(e.id)
    }

    fn step(&mut self, down: bool) {
        let d = self.deepest();
        let l = &mut self.levels[d];
        let n = l.items.len();
        if n == 0 {
            return;
        }
        let mut i = l.hover.unwrap_or(if down { n - 1 } else { 0 });
        for _ in 0..n {
            i = if down { (i + 1) % n } else { (i + n - 1) % n };
            if l.items[i].selectable() {
                l.hover = Some(i);
                l.dirty = true;
                return;
            }
        }
    }

    /// Tecla com a primeira letra do item: vai para o próximo que começa com ela.
    fn jump(&mut self, ch: char) -> bool {
        let d = self.deepest();
        let l = &mut self.levels[d];
        let n = l.items.len();
        let start = l.hover.map_or(0, |h| h + 1);
        let want: String = ch.to_lowercase().collect();
        for k in 0..n {
            let i = (start + k) % n;
            let e = &l.items[i];
            if e.selectable() && e.text.trim_start().to_lowercase().starts_with(&want) {
                l.hover = Some(i);
                l.dirty = true;
                return true;
            }
        }
        false
    }
}

/// Mostra o menu e espera a escolha (0 = nada escolhido), como `TrackPopupMenu` com
/// `TPM_RETURNCMD`. `owner` precisa estar em primeiro plano (como no menu do Windows).
pub fn track(menu: HMENU, flags: TRACK_POPUP_MENU_FLAGS, x: i32, y: i32, owner: HWND) -> usize {
    let native = || unsafe { TrackPopupMenu(menu, flags | TPM_RETURNCMD, x, y, None, owner, None).0 as usize };
    let items = unsafe { read(menu, 0) };
    if items.is_empty() {
        return 0;
    }
    let Some(env) = crate::app::menu_env() else { return native() };
    register();
    let mut t = Tracker { levels: Vec::new(), pending: None, pressed_inside: false, started: Instant::now() };
    if let Err(e) = t.open_level(&env, items, RECT { left: x, top: y, right: x, bottom: y }, flags, None, false) {
        log::warn!("menu em vidro indisponível, usando o do Windows ({e})");
        return native();
    }
    drop(env);
    let root = t.levels[0].win.hwnd;
    let fg = unsafe { GetForegroundWindow() };
    unsafe {
        SetCapture(root);
    }
    crate::watchdog::busy(crate::watchdog::Ui::Menu);
    let result = run(&mut t, root, fg);
    unsafe {
        if GetCapture() == root {
            let _ = ReleaseCapture();
        }
    }
    drop(t);
    crate::app::schedule_trim();
    result as usize
}

/// Muda quando a placa de vídeo é refeita: um menu aberto fecha em vez de desenhar com a antiga.
static GPU_GENERATION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

pub fn gpu_changed() {
    GPU_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn run(t: &mut Tracker, root: HWND, fg: HWND) -> u32 {
    let generation = GPU_GENERATION.load(std::sync::atomic::Ordering::Relaxed);
    let mut msg = MSG::default();
    loop {
        if GPU_GENERATION.load(std::sync::atomic::Ordering::Relaxed) != generation {
            log::info!("menu: fechado porque a parte gráfica foi refeita");
            t.levels.clear();
            return 0;
        }
        unsafe {
            if GetForegroundWindow() != fg {
                log::info!("menu: fechado porque outra janela ficou em primeiro plano");
                return 0;
            }
            if GetCapture() != root {
                log::info!("menu: fechado porque perdeu o mouse");
                return 0;
            }
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return 0;
                }
                let p = msg.pt;
                match msg.message {
                    WM_MOUSEMOVE | WM_NCMOUSEMOVE => t.mouse_move(p),
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_NCLBUTTONDOWN | WM_NCRBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK => {
                        if t.levels.iter().any(|l| l.contains(p)) {
                            t.pressed_inside = true;
                            t.mouse_move(p);
                        } else {
                            // Clique fora fecha o menu (e o clique não vai para a janela de trás).
                            return 0;
                        }
                    }
                    WM_LBUTTONUP | WM_RBUTTONUP => {
                        let ready = t.pressed_inside || t.started.elapsed() > Duration::from_millis(350);
                        t.pressed_inside = false;
                        if !ready {
                            continue;
                        }
                        if let Some(lv) = (0..t.levels.len()).rev().find(|i| t.levels[*i].contains(p)) {
                            t.mouse_move(p);
                            let Some(env) = crate::app::menu_env() else { return 0 };
                            if let Some(id) = t.activate(&env, lv) {
                                return id;
                            }
                        }
                    }
                    WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_MBUTTONUP | WM_KEYUP | WM_SYSKEYUP | WM_CHAR | WM_SYSCHAR | WM_DEADCHAR => {}
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
                        let d = t.deepest();
                        match vk {
                            VK_ESCAPE => {
                                if d == 0 {
                                    return 0;
                                }
                                t.cut(d);
                            }
                            VK_MENU | VK_LWIN | VK_RWIN | VK_F10 => return 0,
                            VK_UP => t.step(false),
                            VK_DOWN => t.step(true),
                            VK_LEFT => {
                                if d > 0 {
                                    t.cut(d);
                                }
                            }
                            VK_RIGHT | VK_RETURN | VK_SPACE => {
                                let Some(env) = crate::app::menu_env() else { return 0 };
                                let is_sub = t.levels[d].hover.is_some_and(|h| t.levels[d].items[h].sub.is_some());
                                if vk == VK_RIGHT && !is_sub {
                                    continue;
                                }
                                if let Some(id) = t.activate(&env, d) {
                                    return id;
                                }
                            }
                            VK_HOME | VK_END => {
                                let l = &mut t.levels[d];
                                let pos = if vk == VK_HOME { l.items.iter().position(Entry::selectable) } else { l.items.iter().rposition(Entry::selectable) };
                                l.hover = pos;
                                l.dirty = true;
                            }
                            _ => {
                                let c = char::from_u32(MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_CHAR) & 0xFFFF).filter(|c| c.is_alphanumeric());
                                if let Some(c) = c {
                                    t.jump(c);
                                }
                            }
                        }
                        t.pending = None;
                    }
                    _ => {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
        // Menu aberto não é trava: o vigia da interface não conta este tempo (as mensagens
        // tratadas acima podem ter trocado a etapa).
        crate::watchdog::idle();
        crate::watchdog::busy(crate::watchdog::Ui::Menu);
        // Uma mensagem acima pode ter refeito a parte gráfica: não desenha com a antiga.
        if GPU_GENERATION.load(std::sync::atomic::Ordering::Relaxed) != generation {
            continue;
        }
        let Some(env) = crate::app::menu_env() else { return 0 };
        t.fire_pending(&env);
        // O laço principal está parado aqui: os submenus que saíram são destruídos por nós.
        let _ = crate::fadeout::tick(Instant::now());
        for l in t.levels.iter_mut() {
            if l.dirty || l.animating() {
                if let Err(e) = l.draw(&env) {
                    log::warn!("menu: falha ao desenhar ({e})");
                    return 0;
                }
            }
        }
        let busy = t.levels.iter().any(|l| l.animating() || l.dirty);
        let wait = if busy {
            8
        } else if t.pending.is_some() {
            30
        } else {
            250
        };
        drop(env);
        unsafe {
            MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mnemonics_are_removed() {
        assert_eq!(strip_mnemonic("&Abrir"), "Abrir");
        assert_eq!(strip_mnemonic("Sons && Vídeo"), "Sons & Vídeo");
        assert_eq!(strip_mnemonic("Sem marca"), "Sem marca");
    }
}
