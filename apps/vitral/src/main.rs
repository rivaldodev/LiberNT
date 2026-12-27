//! Vitral — ilha dinâmica com Vidro Líquido (o dock e a barra superior vêm depois).
//!
//! Atalhos: Ctrl+Alt+Shift+I esconde/mostra a ilha; Ctrl+Alt+Shift+Q sai.
//! Botão direito na ilha abre o menu.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod activity;
mod musictint;
mod shellitems;
mod sunlight;
mod nlsearch;
mod aitext;
mod assistant;
mod voice;
mod annotate;
mod deskgroups;
mod vgroups;
mod winplaces;
mod dragout;
mod recorder;
mod command;
mod flow;
mod layouts;
mod lightglass;
mod deskclick;
mod deskicons;
mod expander;
mod eyedropper;
mod fences;
mod filetools;
mod health;
mod wallpapers;
mod msgprof;
mod netmon;
mod pinwin;
mod qrwin;
mod sounds;
mod quicklook;
mod explorer;
mod miniplayer;
mod frameclock;
mod hoverfx;
mod fadeout;
mod welcome;
mod reading;
mod ruler;
mod app;
mod appearance;
mod agents;
mod appicon;
mod audioprof;
mod apps;
mod autostart;
mod browser;
mod convwheel;
mod ctxmenu;
mod selection;
mod dock;
mod dockcard;
mod dockweather;
mod droptarget;
mod minfx;
mod overview;
mod phone;
mod draw;
mod genie;
mod glasswin;
mod fullbackup;
mod game_overlay;
mod googlebar;
mod island;
mod launcher;
mod menu;
mod shelf;
mod stickies;
mod everything;
mod keyhook;
mod switcher;
mod tiling;
mod rules;
mod options;
mod player;
mod preview;
mod preferences;
mod prod;
mod prodpanel;
mod sys;
mod text;
mod textedit;
mod topbar;
mod toasts;
mod tray;
mod updates;
mod watchdog;
mod wincal;

use std::time::Instant;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA};
use windows_core::w;

#[global_allocator]
static ALLOC: vitral_core::alloc::CountingAlloc = vitral_core::alloc::CountingAlloc;

/// Marca das mensagens WM_COPYDATA do Vitral ("VTRL").
pub const COPYDATA_MAGIC: usize = 0x5654_524C;

/// Envia um aviso de agente para o Vitral que já está aberto.
fn send_agent(name: &str, state: &str, text: &str, project: &str, session: &str) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(app::CLASS_NAME, None) else { return false };
        let fields = [name, state, text, project, session].map(|v| v.replace('\x1f', " "));
        let payload = format!("agente\x1f{}", fields.join("\x1f"));
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_MAGIC,
            cbData: payload.len() as u32,
            lpData: payload.as_ptr() as *mut _,
        };
        let mut result = 0usize;
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        )
        .0 != 0
    }
}

/// Entrega arquivos à roda de conversão do Vitral que já está aberto.
fn send_convert(files: &[std::path::PathBuf]) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(app::CLASS_NAME, None) else { return false };
        // Deixa o Vitral passar para a frente (quem tem a vez agora somos nós, abertos pelo Explorer).
        let mut pid = 0u32;
        windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(pid);
        let list: Vec<String> = files.iter().map(|f| f.display().to_string().replace('\x1f', " ")).collect();
        let payload = format!("converter\x1f{}", list.join("\x1f"));
        let cds = COPYDATASTRUCT { dwData: COPYDATA_MAGIC, cbData: payload.len() as u32, lpData: payload.as_ptr() as *mut _ };
        let mut result = 0usize;
        SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 3000, Some(&mut result)).0 != 0
    }
}

/// Entrega ao Vitral aberto um programa para pôr nos apps (e talvez no dock).
fn send_add_app(file: &std::path::Path, pin: bool) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(app::CLASS_NAME, None) else { return false };
        let payload = format!("app\x1f{}\x1f{}", if pin { "1" } else { "0" }, file.display().to_string().replace('\x1f', " "));
        let cds = COPYDATASTRUCT { dwData: COPYDATA_MAGIC, cbData: payload.len() as u32, lpData: payload.as_ptr() as *mut _ };
        let mut result = 0usize;
        SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 3000, Some(&mut result)).0 != 0
    }
}

fn main() {
    let start = Instant::now();
    let opts = options::Options::parse(std::env::args().skip(1));

    // `vitral --uso-ias`: escreve o uso das IAs em JSON (para scripts) e sai.
    if std::env::args().any(|a| a == "--uso-ias" || a == "--ai-usage") {
        print_ai_usage();
        std::process::exit(0);
    }

    // `vitral --medir-fps`: mostra FPS (janela da frente), CPU e GPU por 5 s e sai.
    if std::env::args().any(|a| a == "--medir-fps") {
        measure_fps();
        std::process::exit(0);
    }

    // Modo "aviso de agente": não abre outra ilha, só avisa a que está aberta.
    if let Some((name, state, text)) = &opts.agent {
        let detected = opts.agent_project.is_none().then(agents::detect_project).flatten();
        let project = opts.agent_project.as_deref().or(detected.as_deref()).unwrap_or("");
        let ok = send_agent(name, state, text, project, opts.agent_session.as_deref().unwrap_or(""));
        std::process::exit(if ok { 0 } else { 1 });
    }

    // Botão direito do Explorer: entrega os arquivos ao Vitral aberto (se não estiver, abre e mostra a roda).
    if !opts.convert.is_empty() && send_convert(&opts.convert) {
        std::process::exit(0);
    }
    if let Some((file, pin)) = &opts.add_app {
        if send_add_app(file, *pin) {
            std::process::exit(0);
        }
    }

    let level = if std::env::var_os("VITRAL_DEBUG").is_some() { log::LevelFilter::Debug } else { log::LevelFilter::Info };
    vitral_core::logging::init("vitral", level);
    std::panic::set_hook(Box::new(|info| {
        log::error!("PANIC: {info}");
        // Nunca deixar o usuário sem barra de tarefas.
        vitral_shell::taskbar::restore();
        // Nem com a tela amarelada pela luz noturna.
        vitral_shell::gamma::reset_if_flagged();
        log::logger().flush();
    }));

    // Uma ilha só por usuário.
    let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\VitralNTIsland")) };
    let open_already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if opts.demo.is_some() && opts.quit_after.is_some() {
        options::set_side_demo();
    } else if open_already {
        // Reinício automático: a ilha antiga está terminando; espera ela soltar a trava.
        let took = opts.restart > 0
            && _mutex.as_ref().is_ok_and(|m| {
                let r = unsafe { WaitForSingleObject(*m, 10_000) };
                r == WAIT_OBJECT_0 || r == WAIT_ABANDONED
            });
        if !took {
            log::info!("o VitralNT já está aberto; saindo");
            return;
        }
    }

    // Cópia importada na sessão anterior: entra no lugar antes de qualquer leitura.
    if !options::side_demo() {
        if let Some(n) = fullbackup::apply_pending(&vitral_core::paths::data_dir()) {
            log::info!("importação: {n} arquivo(s) no lugar (os de antes ficaram em {})", fullbackup::BEFORE);
        }
    }

    let v = vitral_core::winver::get();
    log::info!("VitralNT {} iniciando em {} (build {}) com {:?}", env!("CARGO_PKG_VERSION"), v.label(), v.build, opts);
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Arrastar arquivos da prateleira para fora precisa do OLE.
        let _ = windows::Win32::System::Ole::OleInitialize(None);
    }
    shelf::clear_images();
    watchdog::start(opts.restart);
    msgprof::start();
    let code = app::run(opts, start);
    shelf::clear_images();
    // Arquivos sendo copiados: o Vitral já pode ser aberto de novo, mas este só termina no fim da cópia.
    if let Ok(m) = &_mutex {
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(*m);
            let _ = windows::Win32::Foundation::CloseHandle(*m);
        }
    }
    explorer::wait_files();
    log::logger().flush();
    std::process::exit(code);
}

/// Escreve o uso das IAs em JSON na saída do terminal que chamou (ou no arquivo/pipe).
fn write_out(text: &str) {
    use std::io::Write;
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
    static CONSOLE: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    let has_out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE).is_ok_and(|h| !h.is_invalid() && !h.0.is_null()) };
    if has_out {
        let _ = std::io::stdout().write_all(text.as_bytes());
        let _ = std::io::stdout().flush();
        return;
    }
    let f = CONSOLE.get_or_init(|| {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.ok()?;
        std::fs::OpenOptions::new().write(true).open("CONOUT$").ok()
    });
    if let Some(mut f) = f.as_ref() {
        let _ = f.write_all(text.as_bytes());
    }
}

fn measure_fps() {
    write_out(&format!("permissão para FPS: {}\n", vitral_system::fps::allowed()));
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut fps = match vitral_system::fps::FpsMeter::start() {
        Ok(m) => Some(m),
        Err(e) => {
            write_out(&format!("FPS indisponível: {e:?}\n"));
            None
        }
    };
    let mut gpu = vitral_system::gpu::GpuMeter::new();
    let mut cpu = vitral_system::stats::CpuMeter::default();
    cpu.sample();
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
        }
        let f = fps.as_mut().and_then(|m| m.sample(pid));
        let g = gpu.as_mut().and_then(|g| g.sample());
        let c = cpu.sample();
        write_out(&format!("processo {pid}: FPS {f:?}  CPU {c:?}%  GPU {g:?}%\n"));
    }
}

fn print_ai_usage() {
    use std::io::Write;
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
    let settings = vitral_core::settings::Settings::load();
    let list = vitral_productivity::aiusage::read_all(settings.get_bool("uso_claude_online", false), settings.get_bool("uso_gemini_online", false), settings.get_bool("uso_chatgpt_online", false));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let json = vitral_productivity::aiusage::to_json(&list, now) + "\n";
    // Saída redirecionada (pipe ou arquivo): já existe. Senão, usa o terminal de quem chamou.
    let has_out = unsafe { GetStdHandle(STD_OUTPUT_HANDLE).is_ok_and(|h| !h.is_invalid() && !h.0.is_null()) };
    if has_out {
        let _ = std::io::stdout().write_all(json.as_bytes());
    } else if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) }.is_ok()
        && let Ok(mut f) = std::fs::OpenOptions::new().write(true).open("CONOUT$")
    {
        let _ = f.write_all(json.as_bytes());
    }
}
