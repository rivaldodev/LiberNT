//! Desenho da produtividade na barra superior: painel de Foco (Pomodoro, tarefas,
//! notas, lembretes) e a parte de clima e agenda do calendário.

use std::time::Instant;

use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT};
use windows::Win32::Graphics::DirectWrite::IDWriteFactory;

use vitral_productivity::ics::Occurrence;
use vitral_productivity::pomodoro::{Phase, State};
use vitral_productivity::store::COLUNAS;
use vitral_productivity::time;
use vitral_productivity::weather::{self, Sky};

use crate::draw::{Ctx, TIMER_COLOR, rect};
use crate::prod::{Prod, now_min};
use crate::text::{self, glyph};
use crate::textedit::TextEdit;
use crate::topbar::{PHit, link, sr};

pub const GREEN: (f32, f32, f32) = (0.40, 0.85, 0.50);
pub const ABAS: [&str; 4] = ["Foco", "Tarefas", "Notas", "Lembretes"];

/// Campos de texto do painel de Foco.
pub const F_TASK: usize = 0;
pub const F_NOTE: usize = 1;
pub const F_REMINDER: usize = 2;
/// Campos de texto da configuração da agenda.
pub const F_ICS: usize = 0;
pub const F_CITY: usize = 1;

pub struct FocusView<'a> {
    pub tab: u8,
    pub prod: &'a Prod,
    pub note_open: Option<u64>,
    pub hint: Option<&'a str>,
    pub scroll: f32,
    pub now: Instant,
    pub focus_edit: Option<usize>,
}

fn phase_color(p: Phase) -> (f32, f32, f32) {
    if p == Phase::Focus { TIMER_COLOR } else { GREEN }
}

fn circle(c: &Ctx, cx: f32, cy: f32, r: f32) {
    c.fill_round(sr(c, rect(cx - r, cy - r, r * 2.0, r * 2.0)), c.s(r));
}

fn ring(c: &Ctx, cx: f32, cy: f32, r: f32, width: f32) {
    let px = sr(c, rect(cx - r, cy - r, r * 2.0, r * 2.0));
    unsafe {
        c.d2d.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: px, radiusX: c.s(r), radiusY: c.s(r) }, c.brush, c.s(width), None);
    }
}

fn hover_bg(c: &Ctx, r: D2D_RECT_F, on: bool, radius: f32) {
    let a = crate::hoverfx::mix(&r, on, 0.0, 0.1);
    if a > 0.002 {
        c.white(a);
        c.fill_round(sr(c, r), c.s(radius));
    }
}

fn icon_button(c: &Ctx, r: D2D_RECT_F, g: &str, hover: bool) {
    c.white(crate::hoverfx::mix(&r, hover, 0.1, 0.2));
    c.fill_round(sr(c, r), c.s(8.0));
    c.white(0.9);
    text::draw(c.d2d, &c.fonts.icon, c.brush, g, sr(c, r));
}

/// Desenho do tempo (sol, nuvem, chuva…) feito à mão: a fonte do Windows 10 não tem esses ícones.
pub fn draw_sky(c: &Ctx, cx: f32, cy: f32, size: f32, sky: Sky, day: bool) {
    let u = size / 20.0;
    let sun = |c: &Ctx, x: f32, y: f32, r: f32| {
        if day {
            c.color(1.0, 0.8, 0.3, 1.0);
            circle(c, x, y, r);
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::FRAC_PI_4;
                circle(c, x + a.cos() * r * 1.65, y + a.sin() * r * 1.65, r * 0.2);
            }
        } else {
            c.color(0.85, 0.88, 1.0, 1.0);
            circle(c, x, y, r);
            // Lua: um círculo da cor do fundo "morde" a lua cheia.
            if crate::appearance::light() {
                c.color(0.94, 0.95, 0.97, 1.0);
            } else {
                c.color(0.12, 0.13, 0.17, 1.0);
            }
            circle(c, x + r * 0.55, y - r * 0.35, r * 0.85);
        }
    };
    let cloud = |c: &Ctx, x: f32, y: f32, s: f32, a: f32| {
        c.color(0.88, 0.9, 0.95, a);
        circle(c, x - 4.5 * s, y + 1.0 * s, 3.8 * s);
        circle(c, x + 0.5 * s, y - 1.5 * s, 5.0 * s);
        circle(c, x + 5.0 * s, y + 1.2 * s, 3.6 * s);
        c.fill_round(sr(c, rect(x - 8.0 * s, y + 0.5 * s, 16.5 * s, 4.3 * s)), c.s(2.0 * s));
    };
    match sky {
        Sky::Clear => sun(c, cx, cy, 5.2 * u),
        Sky::PartlyCloudy => {
            sun(c, cx - 3.5 * u, cy - 3.0 * u, 4.2 * u);
            cloud(c, cx + 1.5 * u, cy + 2.5 * u, u * 0.85, 1.0);
        }
        Sky::Cloudy => cloud(c, cx, cy, u, 1.0),
        Sky::Fog => {
            c.color(0.85, 0.87, 0.92, 0.9);
            for k in 0..3 {
                c.fill_round(sr(c, rect(cx - 8.0 * u + (k % 2) as f32 * 2.0 * u, cy - 5.0 * u + k as f32 * 4.5 * u, 14.0 * u, 2.2 * u)), c.s(1.1 * u));
            }
        }
        Sky::Rain | Sky::Snow | Sky::Storm => {
            cloud(c, cx, cy - 3.0 * u, u, 1.0);
            match sky {
                Sky::Rain => {
                    c.color(0.45, 0.7, 1.0, 1.0);
                    for k in 0..3 {
                        c.fill_round(sr(c, rect(cx - 5.0 * u + k as f32 * 4.5 * u, cy + 4.5 * u, 1.6 * u, 4.0 * u)), c.s(0.8 * u));
                    }
                }
                Sky::Snow => {
                    c.white(0.95);
                    for k in 0..3 {
                        circle(c, cx - 4.5 * u + k as f32 * 4.5 * u, cy + 6.5 * u - (k % 2) as f32 * 1.5 * u, 1.2 * u);
                    }
                }
                _ => {
                    c.color(1.0, 0.82, 0.25, 1.0);
                    text::draw(c.d2d, &c.fonts.small_icon, c.brush, glyph::BOLT, sr(c, rect(cx - 6.0 * u, cy + 1.0 * u, 12.0 * u, 10.0 * u)));
                }
            }
        }
    }
}

fn mmss(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

/// Painel de Foco. Devolve a altura do conteúdo da lista (para limitar a rolagem).
pub fn draw_focus(c: &Ctx, dw: &IDWriteFactory, pw: f32, ph: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &FocusView, edits: &mut [TextEdit]) -> f32 {
    let pad = 14.0;
    // Abas.
    let tw = (pw - pad * 2.0) / ABAS.len() as f32;
    c.white(0.08);
    c.fill_round(sr(c, rect(pad, 12.0, pw - pad * 2.0, 30.0)), c.s(9.0));
    for (i, t) in ABAS.iter().enumerate() {
        let r = rect(pad + i as f32 * tw, 12.0, tw, 30.0);
        if i as u8 == v.tab {
            c.white(0.22);
            c.fill_round(sr(c, rect(r.left + 2.0, r.top + 2.0, tw - 4.0, 26.0)), c.s(7.5));
        } else if hover == Some(PHit::Tab(i as u8)) {
            c.white(0.1);
            c.fill_round(sr(c, rect(r.left + 2.0, r.top + 2.0, tw - 4.0, 26.0)), c.s(7.5));
        }
        c.white(if i as u8 == v.tab { 0.98 } else { 0.7 });
        text::draw(c.d2d, &c.fonts.button, c.brush, t, sr(c, r));
        hits.push((PHit::Tab(i as u8), r));
    }
    let top = 54.0;
    match v.tab {
        0 => {
            focus_tab(c, pw, top, hits, hover, v);
            0.0
        }
        1 => tasks_tab(c, dw, pw, ph, top, hits, hover, v, edits),
        2 => {
            notes_tab(c, dw, pw, ph, top, hits, hover, v, edits);
            0.0
        }
        _ => reminders_tab(c, dw, pw, ph, top, hits, hover, v, edits),
    }
}

fn focus_tab(c: &Ctx, pw: f32, top: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &FocusView) {
    let pad = 14.0;
    let p = &v.prod.pomo;
    let total = p.total().as_secs_f32();
    let left = p.left(v.now).unwrap_or(p.total());
    let frac = if p.is_active() { (1.0 - left.as_secs_f32() / total).clamp(0.0, 1.0) } else { 0.0 };
    let (cx, cy, rad) = (pw * 0.5, top + 88.0, 74.0);
    let col = phase_color(p.phase);
    // Anel de progresso (pontinhos bem juntos, sem geometria).
    let n = 120;
    for i in 0..n {
        let t = i as f32 / n as f32;
        let a = -std::f32::consts::FRAC_PI_2 + t * std::f32::consts::TAU;
        if t < frac {
            c.color(col.0, col.1, col.2, 1.0);
        } else {
            c.white(0.12);
        }
        circle(c, cx + a.cos() * rad, cy + a.sin() * rad, 3.6);
    }
    c.white(0.97);
    let secs = (left.as_millis() as u64).div_ceil(1000);
    text::draw(c.d2d, &c.fonts.big, c.brush, &mmss(secs), sr(c, rect(cx - 90.0, cy - 32.0, 180.0, 52.0)));
    let label = match p.state {
        State::Paused { .. } => format!("{} · pausado", p.phase.label()),
        _ => p.phase.label().to_string(),
    };
    c.color(col.0, col.1, col.2, 0.95);
    text::draw(c.d2d, &c.fonts.body_center, c.brush, &label, sr(c, rect(cx - 90.0, cy + 18.0, 180.0, 20.0)));
    // Botões.
    let main = match p.state {
        State::Running { .. } => "Pausar",
        State::Paused { .. } => "Continuar",
        State::Idle => "Começar",
    };
    let bw = 96.0;
    let bx = cx - (bw * 3.0 + 20.0) * 0.5;
    let by = top + 184.0;
    for (k, (id, l)) in [(PHit::PomoStart, main), (PHit::PomoSkip, "Pular"), (PHit::PomoStop, "Parar")].into_iter().enumerate() {
        let r = rect(bx + k as f32 * (bw + 10.0), by, bw, 32.0);
        if k == 0 {
            c.accent(if hover == Some(id) { 0.95 } else { 0.8 });
            c.fill_round(sr(c, r), c.s(9.0));
            c.on_accent(1.0);
            text::draw(c.d2d, &c.fonts.button, c.brush, l, sr(c, r));
        } else {
            link(c, r, hover == Some(id), l);
        }
        hits.push((id, r));
    }
    // Ajustes.
    let cfg = p.cfg;
    let rows = [("Foco", cfg.focus, "min"), ("Pausa curta", cfg.short, "min"), ("Pausa longa", cfg.long, "min"), ("Pausa longa a cada", cfg.every, "focos")];
    let mut y = by + 48.0;
    for (k, (label, val, unit)) in rows.into_iter().enumerate() {
        c.white(0.8);
        text::draw(c.d2d, &c.fonts.body, c.brush, label, sr(c, rect(pad, y, 180.0, 28.0)));
        let minus = rect(pw - pad - 118.0, y + 1.0, 26.0, 26.0);
        let plus = rect(pw - pad - 26.0, y + 1.0, 26.0, 26.0);
        icon_button(c, minus, "\u{E738}", hover == Some(PHit::Adj(k as u8, false)));
        icon_button(c, plus, glyph::ADD, hover == Some(PHit::Adj(k as u8, true)));
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.body_center, c.brush, &format!("{val} {unit}"), sr(c, rect(minus.right, y, plus.left - minus.right, 28.0)));
        hits.push((PHit::Adj(k as u8, false), minus));
        hits.push((PHit::Adj(k as u8, true), plus));
        y += 32.0;
    }
    c.white(0.55);
    let done = p.done;
    let t = match done {
        0 => "Nenhum foco completo hoje".to_string(),
        1 => "Hoje: 1 foco completo".to_string(),
        n => format!("Hoje: {n} focos completos"),
    };
    text::draw(c.d2d, &c.fonts.small, c.brush, &t, sr(c, rect(pad, y + 4.0, pw - pad * 2.0, 18.0)));
}

/// Caixa de texto com o botão "+" ao lado.
fn field_with_add(c: &Ctx, dw: &IDWriteFactory, pw: f32, top: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &FocusView, edits: &mut [TextEdit], idx: usize, add: PHit) {
    let pad = 14.0;
    let fr = rect(pad, top, pw - pad * 2.0 - 40.0, 32.0);
    edits[idx].draw(c, dw, &c.fonts.body, fr, v.focus_edit == Some(idx), hover == Some(PHit::Field(idx as u8)));
    hits.push((PHit::Field(idx as u8), fr));
    let ar = rect(pw - pad - 34.0, top, 34.0, 32.0);
    icon_button(c, ar, glyph::ADD, hover == Some(add));
    hits.push((add, ar));
}

/// Recorte da lista rolável: só deixa clicar no que aparece.
fn clipped(r: D2D_RECT_F, top: f32, bottom: f32) -> Option<D2D_RECT_F> {
    (r.bottom > top && r.top < bottom).then(|| D2D_RECT_F { top: r.top.max(top), bottom: r.bottom.min(bottom), ..r })
}

#[allow(clippy::too_many_arguments)]
fn tasks_tab(c: &Ctx, dw: &IDWriteFactory, pw: f32, ph: f32, top: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &FocusView, edits: &mut [TextEdit]) -> f32 {
    let pad = 14.0;
    field_with_add(c, dw, pw, top, hits, hover, v, edits, F_TASK, PHit::TaskAdd);
    let (lt, lb) = (top + 44.0, ph - 10.0);
    let tasks = &v.prod.store.tasks;
    if tasks.is_empty() {
        c.white(0.45);
        text::draw(c.d2d, &c.fonts.body_center, c.brush, "Nenhuma tarefa. Escreva acima e tecle Enter.", sr(c, rect(pad, lt + 20.0, pw - pad * 2.0, 24.0)));
        return 0.0;
    }
    unsafe {
        c.d2d.PushAxisAlignedClip(&sr(c, rect(0.0, lt, pw, lb - lt)), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
    let mut y = lt - v.scroll;
    for (col, name) in COLUNAS.iter().enumerate() {
        let items: Vec<_> = tasks.iter().filter(|t| t.col as usize == col).collect();
        c.white(0.5);
        text::draw(c.d2d, &c.fonts.small, c.brush, &format!("{name} · {}", items.len()), sr(c, rect(pad + 4.0, y, pw, 22.0)));
        y += 22.0;
        for t in items {
            let row = rect(pad, y, pw - pad * 2.0, 30.0);
            let on = matches!(hover, Some(PHit::TaskRow(i) | PHit::TaskCycle(i) | PHit::TaskDel(i)) if i == t.id);
            hover_bg(c, row, on, 8.0);
            let (bx, by) = (pad + 15.0, y + 15.0);
            match col {
                0 => {
                    c.white(if hover == Some(PHit::TaskCycle(t.id)) { 0.95 } else { 0.6 });
                    ring(c, bx, by, 7.0, 1.4);
                }
                1 => {
                    c.accent(1.0);
                    ring(c, bx, by, 7.0, 1.4);
                    circle(c, bx, by, 3.8);
                }
                _ => {
                    c.color(GREEN.0, GREEN.1, GREEN.2, 1.0);
                    circle(c, bx, by, 8.0);
                    c.color(0.05, 0.06, 0.08, 1.0);
                    text::draw(c.d2d, &c.fonts.small_icon, c.brush, glyph::CHECK, sr(c, rect(bx - 8.0, by - 8.0, 16.0, 16.0)));
                }
            }
            c.white(if col == 2 { 0.45 } else { 0.93 });
            text::draw(c.d2d, &c.fonts.body, c.brush, &t.text, sr(c, rect(pad + 32.0, y, pw - pad * 2.0 - 32.0 - 30.0, 30.0)));
            let del = rect(pw - pad - 28.0, y + 2.0, 26.0, 26.0);
            if on {
                c.white(if hover == Some(PHit::TaskDel(t.id)) { 0.95 } else { 0.55 });
                text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::CLOSE, sr(c, del));
            }
            if let Some(r) = clipped(rect(pad, y, 30.0, 30.0), lt, lb) {
                hits.push((PHit::TaskCycle(t.id), r));
            }
            if let Some(r) = clipped(del, lt, lb) {
                hits.push((PHit::TaskDel(t.id), r));
            }
            if let Some(r) = clipped(row, lt, lb) {
                hits.push((PHit::TaskRow(t.id), r));
            }
            y += 30.0;
        }
        y += 6.0;
    }
    unsafe {
        c.d2d.PopAxisAlignedClip();
    }
    y + v.scroll - lt
}

#[allow(clippy::too_many_arguments)]
fn notes_tab(c: &Ctx, dw: &IDWriteFactory, pw: f32, ph: f32, top: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &FocusView, edits: &mut [TextEdit]) {
    let pad = 14.0;
    if v.note_open.is_some() {
        let back = rect(pad, top, 96.0, 28.0);
        hover_bg(c, back, hover == Some(PHit::NoteBack), 8.0);
        c.white(0.9);
        text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::BACK, sr(c, rect(back.left, top, 26.0, 28.0)));
        text::draw(c.d2d, &c.fonts.body, c.brush, "Notas", sr(c, rect(back.left + 28.0, top, 60.0, 28.0)));
        hits.push((PHit::NoteBack, back));
        let del = rect(pw - pad - 30.0, top, 30.0, 28.0);
        hover_bg(c, del, hover == Some(PHit::NoteDel), 8.0);
        c.white(0.8);
        text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::DELETE, sr(c, del));
        hits.push((PHit::NoteDel, del));
        let fr = rect(pad, top + 36.0, pw - pad * 2.0, ph - top - 36.0 - 12.0);
        edits[F_NOTE].draw(c, dw, &c.fonts.body, fr, v.focus_edit == Some(F_NOTE), false);
        hits.push((PHit::Field(F_NOTE as u8), fr));
        return;
    }
    let nb = rect(pad, top, pw - pad * 2.0, 32.0);
    link(c, nb, hover == Some(PHit::NoteNew), "+  Nova nota");
    hits.push((PHit::NoteNew, nb));
    let notes = &v.prod.store.notes;
    if notes.is_empty() {
        c.white(0.45);
        text::draw(c.d2d, &c.fonts.body_center, c.brush, "Nenhuma nota ainda.", sr(c, rect(pad, top + 60.0, pw - pad * 2.0, 24.0)));
        return;
    }
    let mut y = top + 42.0;
    for n in notes {
        if y + 52.0 > ph - 8.0 {
            break;
        }
        let r = rect(pad, y, pw - pad * 2.0, 52.0);
        c.white(if hover == Some(PHit::NoteOpen(n.id)) { 0.15 } else { 0.08 });
        c.fill_round(sr(c, r), c.s(10.0));
        let mut lines = n.text.lines().filter(|l| !l.trim().is_empty());
        let title = lines.next().unwrap_or("(vazia)");
        let rest: Vec<&str> = lines.take(3).collect();
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.title, c.brush, title, sr(c, rect(pad + 12.0, y + 6.0, pw - pad * 2.0 - 24.0, 20.0)));
        c.white(0.55);
        text::draw(c.d2d, &c.fonts.small, c.brush, &rest.join(" · "), sr(c, rect(pad + 12.0, y + 28.0, pw - pad * 2.0 - 24.0, 16.0)));
        hits.push((PHit::NoteOpen(n.id), r));
        y += 58.0;
    }
}

#[allow(clippy::too_many_arguments)]
fn reminders_tab(c: &Ctx, dw: &IDWriteFactory, pw: f32, ph: f32, top: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &FocusView, edits: &mut [TextEdit]) -> f32 {
    let pad = 14.0;
    field_with_add(c, dw, pw, top, hits, hover, v, edits, F_REMINDER, PHit::RemAdd);
    let (hint, warn) = match v.hint {
        Some(h) => (h, true),
        None => ("Ex.: Pagar a conta amanhã 9h · Remédio todo dia 8h", false),
    };
    if warn {
        c.color(1.0, 0.72, 0.4, 0.95);
    } else {
        c.white(0.45);
    }
    text::draw(c.d2d, &c.fonts.small, c.brush, hint, sr(c, rect(pad + 4.0, top + 36.0, pw - pad * 2.0, 18.0)));
    let (lt, lb) = (top + 60.0, ph - 10.0);
    let now = now_min();
    let mut pending: Vec<_> = v.prod.store.reminders.iter().filter(|r| !r.done).collect();
    pending.sort_by_key(|r| r.at);
    let mut done: Vec<_> = v.prod.store.reminders.iter().filter(|r| r.done).collect();
    done.sort_by_key(|r| std::cmp::Reverse(r.at));
    done.truncate(6);
    if pending.is_empty() && done.is_empty() {
        c.white(0.45);
        text::draw(c.d2d, &c.fonts.body_center, c.brush, "Nenhum lembrete.", sr(c, rect(pad, lt + 16.0, pw - pad * 2.0, 24.0)));
        return 0.0;
    }
    unsafe {
        c.d2d.PushAxisAlignedClip(&sr(c, rect(0.0, lt, pw, lb - lt)), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
    }
    let mut y = lt - v.scroll;
    let row = |c: &Ctx, y: &mut f32, r: &vitral_productivity::store::Reminder, dim: bool, hits: &mut Vec<(PHit, D2D_RECT_F)>| {
        let rr = rect(pad, *y, pw - pad * 2.0, 32.0);
        let on = matches!(hover, Some(PHit::RemRow(i) | PHit::RemDel(i) | PHit::RemRepeat(i)) if i == r.id);
        let repeats = r.repeat != vitral_productivity::store::Repeat::Never;
        hover_bg(c, rr, on, 8.0);
        if dim {
            c.white(0.35);
        } else {
            c.color(1.0, 0.78, 0.35, 1.0);
        }
        text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::BELL, sr(c, rect(pad + 2.0, *y, 28.0, 32.0)));
        c.white(if dim { 0.45 } else { 0.93 });
        text::draw(c.d2d, &c.fonts.body, c.brush, &r.text, sr(c, rect(pad + 34.0, *y, pw - pad * 2.0 - 34.0 - 120.0, 32.0)));
        c.white(if dim { 0.35 } else { 0.7 });
        let when = if repeats && !dim {
            let (_, _, _, hh, mi) = time::from_min(r.at);
            format!("{} {hh}:{mi:02}", vitral_core::i18n::tr(r.repeat.label()))
        } else {
            time::describe(r.at, now)
        };
        let right = if on { pw - pad - 58.0 } else if repeats { pw - pad - 30.0 } else { pw - pad - 6.0 };
        text::draw(c.d2d, &c.fonts.body_right, c.brush, &when, sr(c, rect(right - 130.0, *y, 130.0, 32.0)));
        let del = rect(pw - pad - 28.0, *y + 3.0, 26.0, 26.0);
        let rep = rect(pw - pad - 56.0, *y + 3.0, 26.0, 26.0);
        let rep = if on { rep } else { del };
        if on || repeats {
            if repeats {
                c.accent(if hover == Some(PHit::RemRepeat(r.id)) { 1.0 } else { 0.85 });
            } else {
                c.white(if hover == Some(PHit::RemRepeat(r.id)) { 0.95 } else { 0.55 });
            }
            text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::REPEAT, sr(c, rep));
        }
        if on {
            c.white(if hover == Some(PHit::RemDel(r.id)) { 0.95 } else { 0.55 });
            text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::CLOSE, sr(c, del));
            if let Some(h) = clipped(rep, lt, lb) {
                hits.push((PHit::RemRepeat(r.id), h));
            }
        }
        if let Some(h) = clipped(del, lt, lb) {
            hits.push((PHit::RemDel(r.id), h));
        }
        if let Some(h) = clipped(rr, lt, lb) {
            hits.push((PHit::RemRow(r.id), h));
        }
        *y += 32.0;
    };
    for r in &pending {
        row(c, &mut y, r, false, hits);
    }
    if !done.is_empty() {
        y += 6.0;
        c.white(0.45);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Já avisados", sr(c, rect(pad + 4.0, y, pw, 20.0)));
        y += 22.0;
        for r in &done {
            row(c, &mut y, r, true, hits);
        }
    }
    unsafe {
        c.d2d.PopAxisAlignedClip();
    }
    y + v.scroll - lt
}

// ---------- calendário: clima e agenda ----------

pub struct CalView<'a> {
    pub prod: Option<&'a Prod>,
    /// Dia escolhido (dias desde 1970).
    pub day: i64,
    pub setup: bool,
    pub weather_on: bool,
    pub focus_edit: Option<usize>,
    /// Só a parte do clima (configuração aberta pelo painel do clima).
    pub weather_only: bool,
}

/// Dias do mês (dias desde 1970) que têm algum compromisso.
pub fn busy_days(prod: Option<&Prod>, first_day: i64, n: i64) -> Vec<i64> {
    let Some(p) = prod else { return Vec::new() };
    let mut out: Vec<i64> = Vec::new();
    for o in p.events(first_day * 1440, (first_day + n) * 1440) {
        let (a, b) = (o.start.div_euclid(1440), ((o.end - 1).max(o.start)).div_euclid(1440));
        for d in a..=b {
            if !out.contains(&d) {
                out.push(d);
            }
        }
    }
    out
}

fn day_title(day: i64, today: i64) -> String {
    let (_, m, d) = time::civil_from_days(day);
    match day - today {
        0 => "Hoje".into(),
        1 => "Amanhã".into(),
        -1 => "Ontem".into(),
        _ => vitral_core::i18n::short_date(time::weekday(day) as usize, d as u32, m as u32),
    }
}

/// Parte de baixo do calendário, a partir de `y`. Devolve até onde desenhou.
#[allow(clippy::too_many_arguments)]
pub fn draw_cal_extra(c: &Ctx, dw: &IDWriteFactory, pw: f32, y: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &CalView, edits: &mut [TextEdit]) -> f32 {
    let pad = 14.0;
    if !v.weather_only {
        c.white(0.12);
        c.fill_round(sr(c, rect(pad, y, pw - pad * 2.0, 1.0)), 0.0);
    }
    let mut y = y + 10.0;
    if v.setup {
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.title, c.brush, if v.weather_only { "Clima" } else { "Agenda e clima" }, sr(c, rect(pad, y, pw, 22.0)));
        y += 28.0;
        if !v.weather_only {
        c.white(0.7);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Link da agenda (formato iCal / ICS)", sr(c, rect(pad, y, pw, 16.0)));
        y += 18.0;
        let fr = rect(pad, y, pw - pad * 2.0, 32.0);
        edits[F_ICS].draw(c, dw, &c.fonts.body, fr, v.focus_edit == Some(F_ICS), hover == Some(PHit::Field(F_ICS as u8)));
        hits.push((PHit::Field(F_ICS as u8), fr));
        y += 36.0;
        c.white(0.5);
        for l in ["Todoist: Configurações → Integrações → Calendário (iCal).", "Google: Configurações da agenda → endereço secreto iCal.", "Vários links: separe com espaço."] {
            text::draw(c.d2d, &c.fonts.small, c.brush, l, sr(c, rect(pad, y, pw - pad * 2.0, 16.0)));
            y += 16.0;
        }
        y += 8.0;
        }
        c.white(0.7);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Cidade do clima (vazio = localização do Windows)", sr(c, rect(pad, y, pw, 16.0)));
        y += 18.0;
        let fr = rect(pad, y, pw - pad * 2.0, 32.0);
        edits[F_CITY].draw(c, dw, &c.fonts.body, fr, v.focus_edit == Some(F_CITY), hover == Some(PHit::Field(F_CITY as u8)));
        hits.push((PHit::Field(F_CITY as u8), fr));
        y += 40.0;
        // Liga/desliga o clima.
        let tr = rect(pad, y, pw - pad * 2.0, 28.0);
        hover_bg(c, tr, hover == Some(PHit::WeatherToggle), 8.0);
        c.white(0.85);
        text::draw(c.d2d, &c.fonts.body, c.brush, "Mostrar o clima", sr(c, rect(pad + 6.0, y, 200.0, 28.0)));
        let sw = rect(pw - pad - 46.0, y + 5.0, 38.0, 18.0);
        if v.weather_on {
            c.accent(0.95);
        } else {
            c.white(0.2);
        }
        c.fill_round(sr(c, sw), c.s(9.0));
        c.white(1.0);
        circle(c, if v.weather_on { sw.right - 9.0 } else { sw.left + 9.0 }, sw.top + 9.0, 7.0);
        hits.push((PHit::WeatherToggle, tr));
        y += 38.0;
        let bw = (pw - pad * 2.0 - 10.0) * 0.5;
        let save = rect(pad, y, bw, 32.0);
        c.accent(if hover == Some(PHit::SetupSave) { 0.95 } else { 0.8 });
        c.fill_round(sr(c, save), c.s(9.0));
        c.on_accent(1.0);
        text::draw(c.d2d, &c.fonts.button, c.brush, "Salvar", sr(c, save));
        hits.push((PHit::SetupSave, save));
        let cancel = rect(pad + bw + 10.0, y, bw, 32.0);
        link(c, cancel, hover == Some(PHit::SetupCancel), "Cancelar");
        hits.push((PHit::SetupCancel, cancel));
        y += 42.0;
        c.white(0.4);
        text::draw(c.d2d, &c.fonts.small, c.brush, "O VitralNT só usa a internet para clima, agenda e letras.", sr(c, rect(pad, y, pw - pad * 2.0, 16.0)));
        return y + 16.0 + pad;
    }
    let today = now_min().div_euclid(1440);
    // Agenda do dia escolhido (engrenagem: configurar agenda e clima).
    c.white(0.9);
    text::draw(c.d2d, &c.fonts.title, c.brush, &day_title(v.day, today), sr(c, rect(pad, y, pw - pad * 2.0 - 34.0, 22.0)));
    let gear = rect(pw - pad - 28.0, y - 3.0, 28.0, 28.0);
    hover_bg(c, gear, hover == Some(PHit::AgendaSetup), 8.0);
    c.white(0.7);
    text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::SETTINGS, sr(c, gear));
    hits.push((PHit::AgendaSetup, gear));
    y += 26.0;
    let (has_link, err) = v.prod.map(|p| {
        let s = p.shared.lock().unwrap();
        (s.agenda_ok || s.agenda_err.is_some(), s.agenda_err.clone())
    }).unwrap_or((false, None));
    let events: Vec<Occurrence> = v.prod.map(|p| p.events(v.day * 1440, (v.day + 1) * 1440)).unwrap_or_default();
    if !has_link {
        let r = rect(pad, y, pw - pad * 2.0, 30.0);
        link(c, r, hover == Some(PHit::AgendaSetup), "Conectar sua agenda (Todoist, Google, Outlook…)");
        hits.push((PHit::AgendaSetup, r));
        return y + 30.0;
    }
    if let Some(e) = err.filter(|_| events.is_empty()) {
        c.color(1.0, 0.7, 0.4, 0.9);
        text::draw(c.d2d, &c.fonts.small, c.brush, &format!("Agenda: {e}"), sr(c, rect(pad, y, pw - pad * 2.0, 18.0)));
        y += 22.0;
    } else if events.is_empty() {
        c.white(0.45);
        text::draw(c.d2d, &c.fonts.body, c.brush, "Nada marcado.", sr(c, rect(pad, y, pw, 24.0)));
        y += 26.0;
    }
    let shown = events.len().min(5);
    for o in &events[..shown] {
        let col = if o.all_day { GREEN } else { crate::appearance::accent() };
        c.color(col.0, col.1, col.2, 1.0);
        c.fill_round(sr(c, rect(pad + 2.0, y + 6.0, 3.0, 14.0)), c.s(1.5));
        c.white(0.75);
        let when = if o.all_day {
            "Dia todo".to_string()
        } else {
            let (_, _, _, h, m) = time::from_min(o.start);
            if o.start.div_euclid(1440) < v.day { "continua".into() } else { format!("{h:02}:{m:02}") }
        };
        text::draw(c.d2d, &c.fonts.small, c.brush, &when, sr(c, rect(pad + 12.0, y, 58.0, 26.0)));
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.body, c.brush, &o.title, sr(c, rect(pad + 72.0, y, pw - pad * 2.0 - 72.0, 26.0)));
        y += 26.0;
    }
    if events.len() > shown {
        c.white(0.45);
        text::draw(c.d2d, &c.fonts.small, c.brush, &format!("+ {} compromissos", events.len() - shown), sr(c, rect(pad + 72.0, y, pw, 18.0)));
        y += 18.0;
    }
    y
}

/// Calendário ampliado: os próximos 14 dias, à direita do mês (coluna de `x` com largura `w`).
pub fn draw_upcoming(c: &Ctx, x: f32, w: f32, today: i64, prod: Option<&Prod>) {
    let pad = 14.0;
    c.white(0.12);
    c.fill_round(sr(c, rect(x, pad, 1.0, 540.0)), 0.0);
    let x = x + pad;
    let w = w - pad * 2.0;
    c.white(0.95);
    text::draw(c.d2d, &c.fonts.title, c.brush, "Próximos 14 dias", sr(c, rect(x, pad, w, 28.0)));
    let mut y = pad + 40.0;
    let events: Vec<Occurrence> = prod.map(|p| p.events(today * 1440, (today + 14) * 1440)).unwrap_or_default();
    if events.is_empty() {
        c.white(0.45);
        text::draw(c.d2d, &c.fonts.body, c.brush, "Nada marcado.", sr(c, rect(x, y, w, 24.0)));
        return;
    }
    let mut last_day = i64::MIN;
    for o in &events {
        let day = o.start.div_euclid(1440).max(today);
        if day != last_day {
            if y > 520.0 {
                break;
            }
            last_day = day;
            c.white(0.55);
            text::draw(c.d2d, &c.fonts.small, c.brush, &day_title(day, today), sr(c, rect(x, y, w, 18.0)));
            y += 20.0;
        }
        if y > 530.0 {
            break;
        }
        let col = if o.all_day { GREEN } else { crate::appearance::accent() };
        c.color(col.0, col.1, col.2, 1.0);
        c.fill_round(sr(c, rect(x + 2.0, y + 5.0, 3.0, 14.0)), c.s(1.5));
        c.white(0.75);
        let when = if o.all_day {
            "Dia todo".to_string()
        } else {
            let (_, _, _, h, m) = time::from_min(o.start);
            format!("{h:02}:{m:02}")
        };
        text::draw(c.d2d, &c.fonts.small, c.brush, &when, sr(c, rect(x + 12.0, y, 58.0, 24.0)));
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.body, c.brush, &o.title, sr(c, rect(x + 72.0, y, w - 72.0, 24.0)));
        y += 24.0;
    }
}

// ---------- clima ----------

fn day_name(day: i64, today: i64) -> String {
    match day - today {
        0 => "Hoje".into(),
        1 => "Amanhã".into(),
        _ => {
            // "domingo" → "Domingo", como "Hoje" e "Amanhã" na mesma lista.
            let name = vitral_core::i18n::weekday(time::weekday(day) as usize);
            let mut ch = name.chars();
            ch.next().map(|f| f.to_uppercase().chain(ch).collect()).unwrap_or_default()
        }
    }
}

/// Painel do clima: agora, hoje e os próximos dias. Devolve a altura usada.
pub fn draw_weather(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, prod: Option<&Prod>) -> f32 {
    let pad = 14.0;
    let today = now_min().div_euclid(1440);
    let mut y = pad;
    c.white(0.95);
    text::draw(c.d2d, &c.fonts.title, c.brush, "Clima", sr(c, rect(pad, y, pw - pad * 2.0 - 34.0, 22.0)));
    // Engrenagem: cidade e liga/desliga.
    let gear = rect(pw - pad - 28.0, y - 3.0, 28.0, 28.0);
    hover_bg(c, gear, hover == Some(PHit::WeatherSetup), 8.0);
    c.white(0.7);
    text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::SETTINGS, sr(c, gear));
    hits.push((PHit::WeatherSetup, gear));
    y += 30.0;
    let (data, err) = match prod.map(|p| p.shared.lock().unwrap()) {
        Some(s) => (s.weather.clone().map(|w| (w, s.place.clone())), s.weather_err.clone()),
        None => (None, None),
    };
    let need_city = data.is_none() && prod.is_some_and(|p| p.shared.lock().unwrap().need_city);
    if need_city {
        c.white(0.7);
        text::draw(c.d2d, &c.fonts.body, c.brush, "Para ver o clima na barra, diga onde você está.", sr(c, rect(pad, y, pw - pad * 2.0, 24.0)));
        y += 32.0;
        let r = rect(pad, y, pw - pad * 2.0, 34.0);
        c.accent(if hover == Some(PHit::WeatherSetup) { 0.95 } else { 0.8 });
        c.fill_round(sr(c, r), c.s(9.0));
        c.on_accent(1.0);
        text::draw(c.d2d, &c.fonts.button, c.brush, "Escolha sua cidade", sr(c, r));
        hits.push((PHit::WeatherSetup, r));
        return y + 34.0 + pad;
    }
    let Some((w, place)) = data else {
        let msg = err.map(|e| format!("Clima: {e}")).unwrap_or_else(|| "Clima: buscando…".into());
        let r = rect(pad, y, pw - pad * 2.0, 40.0);
        hover_bg(c, r, hover == Some(PHit::WeatherSetup), 8.0);
        c.white(0.6);
        text::draw(c.d2d, &c.fonts.body, c.brush, &msg, sr(c, rect(pad + 8.0, y, pw - pad * 2.0 - 16.0, 40.0)));
        hits.push((PHit::WeatherSetup, r));
        return y + 40.0 + pad;
    };
    // Agora: céu grande, temperatura, descrição e lugar.
    draw_sky(c, pad + 30.0, y + 30.0, 50.0, weather::sky(w.code), w.is_day);
    c.white(0.97);
    text::draw(c.d2d, &c.fonts.big, c.brush, &format!("{:.0}°", w.temp), sr(c, rect(pad + 66.0, y, 110.0, 50.0)));
    let now_day = w.days.iter().find(|d| d.day == today);
    if let Some(d) = now_day {
        // Máxima e mínima de hoje, à direita.
        c.white(0.9);
        text::draw(c.d2d, &c.fonts.body_right, c.brush, &format!("↑ {:.0}°   ↓ {:.0}°", d.max, d.min), sr(c, rect(pw - pad - 140.0, y + 6.0, 140.0, 20.0)));
        if let Some(rain) = d.rain {
            c.color(0.55, 0.78, 1.0, 0.95);
            text::draw(c.d2d, &c.fonts.body_right, c.brush, &format!("☂ {rain}%"), sr(c, rect(pw - pad - 140.0, y + 28.0, 140.0, 20.0)));
        }
    }
    y += 54.0;
    c.white(0.85);
    text::draw(c.d2d, &c.fonts.body, c.brush, weather::describe(w.code), sr(c, rect(pad, y, pw - pad * 2.0, 20.0)));
    y += 20.0;
    if !place.is_empty() {
        c.white(0.5);
        text::draw(c.d2d, &c.fonts.small, c.brush, &place, sr(c, rect(pad, y, pw - pad * 2.0, 16.0)));
        y += 18.0;
    }
    y += 8.0;
    c.white(0.12);
    c.fill_round(sr(c, rect(pad, y, pw - pad * 2.0, 1.0)), 0.0);
    y += 10.0;
    c.white(0.5);
    text::draw(c.d2d, &c.fonts.small, c.brush, "Próximos dias", sr(c, rect(pad, y, pw - pad * 2.0, 16.0)));
    y += 20.0;
    // Dias: nome, céu, chance de chuva e faixa da mínima à máxima.
    let days: Vec<_> = w.days.iter().filter(|d| d.day >= today).take(5).collect();
    let lo = days.iter().map(|d| d.min).fold(f32::MAX, f32::min);
    let hi = days.iter().map(|d| d.max).fold(f32::MIN, f32::max);
    let span = (hi - lo).max(1.0);
    let (bx0, bx1) = (pad + 196.0, pw - pad - 40.0);
    for d in days {
        let rh = 34.0;
        let cy = y + rh * 0.5;
        c.white(0.92);
        text::draw(c.d2d, &c.fonts.body, c.brush, &day_name(d.day, today), sr(c, rect(pad, y, 104.0, rh)));
        draw_sky(c, pad + 118.0, cy, 18.0, weather::sky(d.code), true);
        if let Some(rain) = d.rain.filter(|r| *r >= 10) {
            c.color(0.55, 0.78, 1.0, 0.95);
            text::draw(c.d2d, &c.fonts.small, c.brush, &format!("{rain}%"), sr(c, rect(pad + 132.0, y, 40.0, rh)));
        }
        c.white(0.55);
        text::draw(c.d2d, &c.fonts.body_right, c.brush, &format!("{:.0}°", d.min), sr(c, rect(bx0 - 40.0, y, 34.0, rh)));
        c.white(0.1);
        c.fill_round(sr(c, rect(bx0, cy - 2.0, bx1 - bx0, 4.0)), c.s(2.0));
        let a = bx0 + (d.min - lo) / span * (bx1 - bx0);
        let b = bx0 + (d.max - lo) / span * (bx1 - bx0);
        c.color(1.0, 0.72, 0.32, 0.95);
        c.fill_round(sr(c, rect(a, cy - 2.0, (b - a).max(4.0), 4.0)), c.s(2.0));
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.body, c.brush, &format!("{:.0}°", d.max), sr(c, rect(bx1 + 6.0, y, 36.0, rh)));
        y += rh;
    }
    y += 8.0;
    c.white(0.35);
    text::draw(c.d2d, &c.fonts.small, c.brush, "Dados do Open-Meteo.com", sr(c, rect(pad, y, pw - pad * 2.0, 16.0)));
    y + 16.0 + pad
}
