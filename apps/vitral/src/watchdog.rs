//! Vigia da thread da interface: se ela ficar presa por mais de 4 s, registra no log em que
//! etapa estava (e quanto tempo durou); se passar de 15 s, a ilha se reinicia sozinha.

use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Ui {
    Waiting = 0,
    Messages,
    Drawing,
    Music,
    Lyrics,
    Cover,
    Menu,
    Fullscreen,
    Sound,
    Dock,
    Foreground,
    Timers,
    Taskbar,
    DrawIsland,
    DrawDock,
    DrawBar,
    DrawPanels,
    Desks,
    Bar,
    Launcher,
    Display,
    Agenda,
}

impl Ui {
    fn from_u8(v: u8) -> Self {
        use Ui::*;
        [Waiting, Messages, Drawing, Music, Lyrics, Cover, Menu, Fullscreen, Sound, Dock, Foreground, Timers, Taskbar, DrawIsland, DrawDock, DrawBar, DrawPanels, Desks, Bar, Launcher, Display, Agenda].get(v as usize).copied().unwrap_or(Messages)
    }

    pub fn label(self) -> &'static str {
        match self {
            Ui::Waiting => "esperando",
            Ui::Messages => "tratando mensagens do Windows",
            Ui::Drawing => "desenhando",
            Ui::Music => "atualizando a música",
            Ui::Lyrics => "atualizando a letra",
            Ui::Cover => "preparando a capa",
            Ui::Menu => "menu aberto",
            Ui::Fullscreen => "verificando tela cheia",
            Ui::Sound => "lendo o dispositivo de som",
            Ui::Dock => "atualizando o dock",
            Ui::Foreground => "reagindo à troca de janela",
            Ui::Timers => "tarefas periódicas",
            Ui::Taskbar => "escondendo a barra do Windows",
            Ui::DrawIsland => "desenhando a ilha",
            Ui::DrawDock => "desenhando o dock",
            Ui::DrawBar => "desenhando a barra",
            Ui::DrawPanels => "desenhando painéis",
            Ui::Desks => "lendo as áreas de trabalho",
            Ui::Bar => "atualizando a barra superior",
            Ui::Launcher => "desenhando a busca e a grade de apps",
            Ui::Display => "arrumando tudo depois de os monitores mudarem",
            Ui::Agenda => "conferindo agenda, assistentes e música",
        }
    }
}

/// Etapa e início do trabalho na mesma leitura. Zero significa que a UI está ociosa.
static ACTIVITY: AtomicU64 = AtomicU64::new(0);
/// Janela principal da interface para confirmar responsividade em loops modais.
static UI_HWND: AtomicIsize = AtomicIsize::new(0);

/// Mantém o HWND principal registrado no vigia enquanto a janela da ilha existir.
pub struct WindowGuard;

impl WindowGuard {
    pub fn attach(hwnd: windows::Win32::Foundation::HWND) -> Self {
        UI_HWND.store(hwnd.0 as isize, Release);
        Self
    }
}

impl Drop for WindowGuard {
    fn drop(&mut self) {
        detach_window();
        idle();
    }
}

pub fn detach_window() {
    UI_HWND.store(0, Release);
}

fn clock() -> u64 {
    // O tempo de suspensão e hibernação não conta como tempo de travamento.
    let awake_ticks = unsafe { windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTimePrecise() };
    awake_ticks / 10_000 + 1
}

fn activity(since: u64, stage: Ui) -> u64 {
    (since << 8) | stage as u64
}

fn unpack_activity(value: u64) -> (u64, Ui) {
    (value >> 8, Ui::from_u8(value as u8))
}

/// Inicia um ciclo após a interface demonstrar que segue respondendo.
pub fn progress(stage: Ui) {
    ACTIVITY.store(activity(clock(), stage), Relaxed);
}

/// Atualiza a etapa dentro do mesmo ciclo, preservando o início para detectar travamentos.
pub fn busy(stage: Ui) {
    let (since, _) = unpack_activity(ACTIVITY.load(Relaxed));
    let since = if since == 0 { clock() } else { since };
    ACTIVITY.store(activity(since, stage), Relaxed);
}

pub fn idle() {
    ACTIVITY.store(0, Relaxed);
}


/// Intervalo alvo entre verificações do vigia.
const POLL_INTERVAL_MS: u64 = 2_000;
/// Pausa mínima após uma sondagem longa, para evitar giro ocupado sob contenção.
const MIN_POLL_SLEEP_MS: u64 = 200;
/// Tempo sem resposta antes de registrar aviso no log.
const WARN_AFTER_MS: u64 = 4_000;
/// Tempo máximo de espera da sondagem WM_NULL.
const PROBE_TIMEOUT_MS: u32 = 1_000;
/// Depois de tanto tempo presa, a interface é dada como travada e a ilha se reinicia.
const RESTART_AFTER_MS: u64 = 15_000;
/// Reinícios automáticos por sessão (depois disso só registra, para não entrar em laço).
const MAX_RESTARTS: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Probe {
    NoWindow,
    InvalidWindow,
    Responsive,
    Hung,
}

fn probe_window() -> Probe {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsWindow, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_NULL,
    };
    let raw = UI_HWND.load(Acquire);
    if raw == 0 {
        return Probe::NoWindow;
    }
    let hwnd = HWND(raw as *mut _);
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Probe::InvalidWindow;
        }
        let mut result = 0usize;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            PROBE_TIMEOUT_MS,
            Some(&mut result),
        )
        .0 != 0;
        if ok {
            Probe::Responsive
        } else if UI_HWND.load(Acquire) != raw || !IsWindow(Some(hwnd)).as_bool() {
            Probe::InvalidWindow
        } else {
            Probe::Hung
        }
    }
}

fn next_sleep_ms(elapsed_ms: u64) -> u64 {
    POLL_INTERVAL_MS.saturating_sub(elapsed_ms).max(MIN_POLL_SLEEP_MS)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Step {
    recovered: Option<(Ui, u64)>,
    warn: Option<Ui>,
    restart: Option<Ui>,
    gave_up: bool,
}

struct Monitor {
    restarts: u32,
    /// `(since_do_ciclo, inicio_efetivo_da_trava, etapa)` do aviso já registrado.
    reported: Option<(u64, u64, Ui)>,
    /// `(since_do_ciclo, ultimo_clock_responsivo)` confirmado por WM_NULL no ciclo atual.
    alive_in_cycle: Option<(u64, u64)>,
    gave_up: bool,
}

impl Monitor {
    fn new(restarts: u32) -> Self {
        Self { restarts, reported: None, alive_in_cycle: None, gave_up: false }
    }

    fn step(
        &mut self,
        snapshot: u64,
        mut now_fn: impl FnMut() -> u64,
        mut current_activity: impl FnMut() -> u64,
        mut probe_fn: impl FnMut() -> Probe,
    ) -> Step {
        let mut out = Step::default();
        let (since, stage) = unpack_activity(snapshot);

        if let Some((s, hang_since, st)) = self.reported {
            if s != since {
                out.recovered = Some((st, now_fn().saturating_sub(hang_since)));
                self.reported = None;
            }
        }
        if self.alive_in_cycle.is_some_and(|(s, _)| s != since) {
            self.alive_in_cycle = None;
        }
        if since == 0 || stage == Ui::Menu {
            return out;
        }

        let hang_since = match self.alive_in_cycle {
            Some((s, alive)) if s == since => since.max(alive),
            _ => since,
        };
        let mut now = now_fn();
        let mut stuck = now.saturating_sub(hang_since);

        let need_warn = self.reported.is_none() && stuck > WARN_AFTER_MS;
        let need_restart_probe = !self.gave_up && stuck > RESTART_AFTER_MS.saturating_sub(PROBE_TIMEOUT_MS as u64);
        if !need_warn && !need_restart_probe {
            return out;
        }

        let probe = probe_fn();
        now = now_fn();
        match probe {
            Probe::Responsive => {
                if let Some((_, prev_hang, st)) = self.reported.take() {
                    out.recovered = Some((st, now.saturating_sub(prev_hang)));
                }
                self.alive_in_cycle = Some((since, now));
                return out;
            }
            Probe::InvalidWindow => return out,
            Probe::NoWindow | Probe::Hung => {}
        }

        if current_activity() != snapshot {
            return out;
        }

        stuck = now.saturating_sub(hang_since);
        if self.reported.is_none() && stuck > WARN_AFTER_MS {
            out.warn = Some(stage);
            self.reported = Some((since, hang_since, stage));
        }
        if stuck > RESTART_AFTER_MS && !self.gave_up {
            if self.restarts >= MAX_RESTARTS {
                out.gave_up = true;
                self.gave_up = true;
            } else {
                out.restart = Some(stage);
            }
        }
        out
    }
}

pub fn start(restarts: u32) {
    clock();
    let _ = std::thread::Builder::new().name("vitral-vigia-ui".into()).stack_size(64 * 1024).spawn(move || {
        let mut monitor = Monitor::new(restarts);
        let mut wait = Duration::from_millis(POLL_INTERVAL_MS);
        loop {
            std::thread::sleep(wait);
            let tick_start = clock();
            let snapshot = ACTIVITY.load(Relaxed);
            let step = monitor.step(snapshot, clock, || ACTIVITY.load(Relaxed), probe_window);
            if let Some((st, took_ms)) = step.recovered {
                let took = took_ms as f32 / 1000.0;
                log::warn!("interface voltou a responder (ficou presa em \"{}\" por cerca de {took:.0} s)", st.label());
            }
            if let Some(stage) = step.warn {
                log::warn!("interface presa há mais de 4 s em \"{}\" ({})", stage.label(), context());
            }
            if step.gave_up {
                log::error!("interface travada de novo, mas já houve {restarts} reinícios nesta sessão; não reinicio mais");
            }
            if let Some(stage) = step.restart && ACTIVITY.load(Relaxed) == snapshot {
                restart_now(stage, restarts + 1);
            }
            wait = Duration::from_millis(next_sleep_ms(clock().saturating_sub(tick_start)));
        }
    });
}

/// O que pode estar segurando a interface: o programa da frente e se o Explorer responde.
/// Só leituras que nunca esperam por outro programa.
fn context() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, IsHungAppWindow};
    unsafe {
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let exe = crate::apps::process_exe(pid).map(|e| e.rsplit('\\').next().unwrap_or_default().to_string()).unwrap_or_else(|| "?".into());
        let explorer = match vitral_shell::taskbar::tray_windows().first() {
            Some(h) if IsHungAppWindow(*h).as_bool() => "Explorer sem responder",
            Some(_) => "Explorer respondendo",
            None => "barra do Explorer não encontrada",
        };
        let fg_hung = !fg.is_invalid() && IsHungAppWindow(fg).as_bool();
        format!("janela da frente: {exe}{}; {explorer}", if fg_hung { " (sem responder)" } else { "" })
    }
}

/// Abre uma ilha nova e encerra esta na hora (sem rodar a limpeza normal, que poderia
/// esbarrar na mesma trava que prendeu a interface).
fn restart_exit_code(spawned_pid: Option<u32>, handoff_recorded: bool) -> u32 {
    if spawned_pid.is_some() && handoff_recorded {
        vitral_shell::handoff::EXIT_RESTART
    } else {
        vitral_shell::handoff::EXIT_FORCE_STOP
    }
}

/// Fecha e abre de novo a pedido da pessoa (para uma cópia importada valer). Só volta se falhar.
pub fn relaunch() {
    log::info!("abrindo o VitralNT de novo");
    relaunch_as(1);
}

/// Etapa que a tela está fazendo agora.
pub fn stage() -> Ui {
    unpack_activity(ACTIVITY.load(Relaxed)).1
}

fn restart_now(stage: Ui, n: u32) {
    log::error!("interface travada há mais de {} s em \"{}\"; reiniciando a ilha ({n}º reinício)", RESTART_AFTER_MS / 1000, stage.label());
    relaunch_as(n);
}

fn relaunch_as(n: u32) {
    let mut args: Vec<String> = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == "--reinicio" {
            it.next();
        } else {
            args.push(a);
        }
    }
    args.push("--reinicio".into());
    args.push(n.to_string());
    let exit_code = match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(&args).env_remove("VITRAL_TESTE").spawn()) {
        Ok(child) => {
            let new_pid = child.id();
            let recorded = vitral_shell::handoff::begin(std::process::id(), new_pid);
            if recorded {
                log::info!("ilha nova aberta (pid {new_pid}); encerrando esta para passagem de bastão");
            } else {
                vitral_shell::handoff::clear();
                log::warn!("ilha nova aberta (pid {new_pid}), mas não deu para gravar o handoff; encerrando em modo seguro");
            }
            restart_exit_code(Some(new_pid), recorded)
        }
        Err(e) => {
            vitral_shell::handoff::clear();
            log::error!("não deu para abrir a ilha nova: {e}");
            restart_exit_code(None, false)
        }
    };
    log::logger().flush();
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        let _ = TerminateProcess(GetCurrentProcess(), exit_code);
    }
}

/// Só para testar o vigia: `VITRAL_TESTE=interface` prende a interface por 30 s uma vez.
pub fn test_hang() {
    use std::sync::atomic::AtomicBool;
    static DONE: AtomicBool = AtomicBool::new(false);
    static FIRST: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    // Espera uns segundos depois de abrir (a barra do Windows já escondida, a bandeja ligada).
    let first = *FIRST.get_or_init(Instant::now);
    if first.elapsed() < Duration::from_secs(6) {
        return;
    }
    if std::env::var("VITRAL_TESTE").as_deref() == Ok("interface") && !DONE.swap(true, Relaxed) {
        log::warn!("teste: prendendo a interface de propósito");
        std::thread::sleep(Duration::from_secs(30));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn responsive_modal_avoids_warn_and_restart_even_when_timer_changes_stage() {
        let mut m = Monitor::new(0);
        let probes = Cell::new(0u32);
        let t = Cell::new(1_000u64);
        let since = 1_000u64;

        for i in 1..=12 {
            t.set(since + i * 2_000);
            let stage = if i % 2 == 0 { Ui::Taskbar } else { Ui::Messages };
            let snap = activity(since, stage);
            let step = m.step(
                snap,
                || t.get(),
                || snap,
                || {
                    probes.set(probes.get() + 1);
                    Probe::Responsive
                },
            );
            assert_eq!(step, Step::default());
        }
        // Sonda só quando passa de 4 s desde a última confirmação, não a cada tick de 2 s.
        assert_eq!(probes.get(), 4);
    }

    #[test]
    fn hang_after_responsive_modal_counts_from_last_alive() {
        let mut m = Monitor::new(0);
        let since = 1_000u64;
        let snap = activity(since, Ui::Messages);
        let t = Cell::new(21_000u64);

        // Modal responsivo em t = 21 s.
        let s = m.step(snap, || t.get(), || snap, || Probe::Responsive);
        assert_eq!(s, Step::default());

        // Trava a partir de 21 s: em 25 s (4 s) ainda não avisa; em 25.1 s (> 4 s) avisa.
        t.set(25_000);
        assert_eq!(m.step(snap, || t.get(), || snap, || Probe::Hung), Step::default());

        t.set(25_100);
        let s = m.step(
            snap,
            || t.get(),
            || snap,
            || {
                t.set(t.get() + PROBE_TIMEOUT_MS as u64);
                Probe::Hung
            },
        );
        assert_eq!(s.warn, Some(Ui::Messages));
        assert_eq!(s.restart, None);

        // Em 35.1 s (14.1 s desde last_alive), sonda de 1 s completa 15.1 s e reinicia sem atraso extra.
        t.set(35_100);
        let s = m.step(
            snap,
            || t.get(),
            || snap,
            || {
                t.set(t.get() + PROBE_TIMEOUT_MS as u64);
                Probe::Hung
            },
        );
        assert_eq!(s.restart, Some(Ui::Messages));
    }

    #[test]
    fn real_hang_does_not_probe_between_warn_and_restart_window() {
        let mut m = Monitor::new(0);
        let since = 1_000u64;
        let snap = activity(since, Ui::DrawIsland);
        let probes = Cell::new(0u32);
        let t = Cell::new(5_100u64);

        let warn = m.step(
            snap,
            || t.get(),
            || snap,
            || {
                probes.set(probes.get() + 1);
                Probe::Hung
            },
        );
        assert_eq!(warn.warn, Some(Ui::DrawIsland));
        assert_eq!(probes.get(), 1);

        for ms in [7_100, 9_100, 11_100, 13_100] {
            t.set(ms);
            assert_eq!(m.step(snap, || t.get(), || snap, || {
                probes.set(probes.get() + 1);
                Probe::Hung
            }), Step::default());
        }
        assert_eq!(probes.get(), 1);
    }

    #[test]
    fn invalid_window_or_progress_during_probe_cancels_restart() {
        let mut m = Monitor::new(0);
        let snap = activity(1_000, Ui::Messages);
        assert_eq!(m.step(snap, || 20_000, || snap, || Probe::InvalidWindow), Step::default());
        assert_eq!(m.step(snap, || 20_000, || activity(19_500, Ui::Messages), || Probe::Hung), Step::default());
        assert_eq!(next_sleep_ms(0), POLL_INTERVAL_MS);
        assert_eq!(next_sleep_ms(1_000), 1_000);
        assert_eq!(next_sleep_ms(5_000), MIN_POLL_SLEEP_MS);
    }

    #[test]
    fn restart_exit_code_requires_spawn_and_recorded_handoff() {
        assert_eq!(restart_exit_code(Some(4242), true), vitral_shell::handoff::EXIT_RESTART);
        assert_eq!(restart_exit_code(Some(4242), false), vitral_shell::handoff::EXIT_FORCE_STOP);
        assert_eq!(restart_exit_code(None, true), vitral_shell::handoff::EXIT_FORCE_STOP);
        assert_eq!(restart_exit_code(None, false), vitral_shell::handoff::EXIT_FORCE_STOP);
    }
}
