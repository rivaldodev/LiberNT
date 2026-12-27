//! Vigia do Vitral (`vitral-guard.exe`).
//!
//! Fica parado esperando o Vitral. Devolve a barra de tarefas do Windows quando:
//! - o Vitral fecha (normalmente ou de repente);
//! - o Vitral para de responder por 5 s;
//! - você aperta o atalho de emergência **Ctrl+Alt+Shift+F12** (funciona mesmo com o Vitral travado).
//!
//! Se o Vitral **cair por erro** (ou ficar travado até o vigia precisar fechá-lo), o vigia abre
//! o Vitral de novo depois de devolver a barra. No máximo 3 vezes em 10 minutos; depois desiste
//! e deixa a barra do Windows à mostra. Nunca reabre quando você mandou fechar, usou o atalho de
//! emergência, fechou pelo Gerenciador de Tarefas ou o Windows está desligando.
//!
//! Gasta ~1 MB e nada de CPU: acorda a cada 2 s só para ver se o Vitral responde.
//! Uso: `vitral-guard.exe --pid <processo do Vitral>`.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::Write;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, TRUE, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::Threading::{
    CreateMutexW, GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, VK_F12};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, PWSTR, w};

use vitral_shell::{handoff, taskbar};

/// Prazo após detectar travamento antes de encerrar o Vitral à força (deixa o vigia interno tentar reiniciar aos 15 s).
const FORCE_KILL_AFTER: Duration = Duration::from_secs(16);
/// Reaberturas automáticas permitidas dentro de `REOPEN_WINDOW`.
const MAX_REOPENS: usize = 3;
const REOPEN_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Espera antes de reabrir (deixa o Explorer assentar depois de devolver a barra).
const REOPEN_DELAY: Duration = Duration::from_secs(2);

fn log(msg: &str) {
    let base = std::env::var_os("APPDATA").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join("VitralNT").join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join("vigia.log");
    if std::fs::metadata(&p).map(|m| m.len() > 256 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&p, dir.join("vigia.log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "[{t}] {msg}");
    }
}

/// Janela principal do Vitral de um processo (classe da ilha).
fn vitral_window(pid: Option<u32>) -> Option<(HWND, u32)> {
    struct S {
        pid: Option<u32>,
        found: Option<(HWND, u32)>,
    }
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let s = &mut *(lp.0 as *mut S);
            let mut buf = [0u16; 32];
            let n = GetClassNameW(h, &mut buf);
            if String::from_utf16_lossy(&buf[..n.max(0) as usize]) != "VitralNTIsland" {
                return TRUE;
            }
            let mut p = 0u32;
            GetWindowThreadProcessId(h, Some(&mut p));
            if s.pid.is_none_or(|want| want == p) {
                s.found = Some((h, p));
                return BOOL(0);
            }
            TRUE
        }
    }
    let mut s = S { pid, found: None };
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut s as *mut _ as isize));
    }
    s.found
}

/// O Vitral responde (espera até 5 s)?
fn responds(h: HWND) -> bool {
    let mut r = 0usize;
    unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, 5000, Some(&mut r)).0 != 0 }
}

/// Devolve a barra. Se o Vitral travado estiver segurando a conversa com o Explorer
/// (a bandeja da barra superior passa por ele), fecha o Vitral e tenta de novo.
fn give_back(why: &str, proc: Option<HANDLE>) -> bool {
    if taskbar::saved().is_none() && !taskbar::is_hidden() {
        return true;
    }
    log(&format!("devolvendo a barra de tarefas: {why}"));
    if taskbar::restore() {
        return true;
    }
    if let Some(p) = proc {
        unsafe {
            log("o Explorer não respondeu a tempo (o VitralNT travado está no meio); fechando o VitralNT");
            let _ = TerminateProcess(p, handoff::EXIT_FORCE_STOP);
            let _ = WaitForSingleObject(p, 3000);
        }
        if taskbar::restore() {
            return true;
        }
    }
    log("o Explorer não confirmou a restauração; o vigia pediu que a barra apareça");
    false
}

/// Só autoriza adoção quando o processo saiu explicitamente com `EXIT_RESTART` e há handoff correspondente.
fn handoff_target(restored: bool, exit_code: Option<u32>, pending: Option<handoff::Handoff>, exited_pid: u32) -> Option<u32> {
    if !restored || exit_code != Some(handoff::EXIT_RESTART) {
        return None;
    }
    let h = pending?;
    if h.from_pid == exited_pid && h.to_pid != 0 && h.to_pid != exited_pid {
        Some(h.to_pid)
    } else {
        None
    }
}

/// Código de saída de uma queda por erro (acesso inválido, `panic`, estouro de pilha...):
/// os códigos de exceção do Windows (0xC0000000 em diante) e o ponto de parada (0x80000003).
/// Saída normal (0), Gerenciador de Tarefas/`taskkill` (1), `Stop-Process` (0xFFFFFFFF),
/// emergência (3) e reinício (42) não contam.
fn is_crash(code: u32) -> bool {
    (code >= 0xC000_0000 && code != u32::MAX) || code == 0x8000_0003
}

/// O vigia deve abrir o Vitral de novo?
fn should_reopen(exit_code: Option<u32>, hung_killed: bool, shutting_down: bool, recent: usize) -> bool {
    !shutting_down && recent < MAX_REOPENS && (hung_killed || exit_code.is_some_and(is_crash))
}

/// Caminho do programa do processo (funciona mesmo depois que ele terminou, com a alça aberta).
fn process_exe(proc: HANDLE) -> Option<std::path::PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }
        .ok()
        .map(|_| std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

/// Abre o Vitral de novo e devolve o PID novo (a adoção é a mesma do reinício interno).
fn reopen(exe: &std::path::Path, n: usize) -> Option<u32> {
    if !exe.is_file() {
        log(&format!("não reabro: {} não existe mais (desinstalado ou movido)", exe.display()));
        return None;
    }
    std::thread::sleep(REOPEN_DELAY);
    match std::process::Command::new(exe).arg("--reinicio").arg(n.to_string()).spawn() {
        Ok(c) => {
            log(&format!("VitralNT reaberto pelo vigia (pid {}, {n}ª vez nos últimos 10 min)", c.id()));
            Some(c.id())
        }
        Err(e) => {
            log(&format!("não deu para reabrir o VitralNT: {e}"));
            None
        }
    }
}

fn should_force_kill_hung(hung_elapsed: Option<Duration>, state_saved: bool, already_killed: bool) -> bool {
    state_saved && !already_killed && hung_elapsed.is_some_and(|d| d >= FORCE_KILL_AFTER)
}

/// Confirma que o PID esperado do reinício está vivo, abriu `VitralIsland` e responde a `WM_NULL`
/// antes de adotá-lo e liberar o novo ocultamento da barra.
unsafe fn adopt_restarted(target_pid: u32, guard_ready_msg: u32) -> Option<u32> {
    unsafe {
        let Ok(proc) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, target_pid) else {
            log(&format!("nova instância do VitralNT ({target_pid}) não está rodando; mantendo a barra visível"));
            handoff::clear();
            return None;
        };
        let until = Instant::now() + Duration::from_secs(12);
        let mut adopted = None;
        while Instant::now() < until {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY || msg.message == WM_QUIT {
                    log("passagem de bastão interrompida (atalho de emergência ou saída); mantendo a barra visível");
                    let _ = CloseHandle(proc);
                    handoff::clear();
                    return None;
                }
            }
            if WaitForSingleObject(proc, 0) == WAIT_OBJECT_0 {
                log(&format!("nova instância do VitralNT ({target_pid}) encerrou antes de responder; mantendo a barra visível"));
                break;
            }
            if let Some((h, found_pid)) = vitral_window(Some(target_pid)) {
                if found_pid == target_pid && responds(h) {
                    handoff::clear();
                    if guard_ready_msg != 0 && PostMessageW(Some(h), guard_ready_msg, WPARAM(target_pid as usize), LPARAM(0)).is_ok() {
                        log(&format!("nova instância do VitralNT ({target_pid}) confirmada e respondendo; continuando de vigia"));
                        adopted = Some(target_pid);
                    } else {
                        log("não deu para confirmar a passagem de bastão; mantendo a barra visível");
                    }
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let _ = CloseHandle(proc);
        if adopted.is_none() {
            handoff::clear();
            log(&format!("nova instância do VitralNT ({target_pid}) não respondeu a tempo; mantendo a barra visível"));
        }
        adopted
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut pid = None;
    while let Some(a) = args.next() {
        if a == "--pid" {
            pid = args.next().and_then(|v| v.parse::<u32>().ok());
        }
    }
    unsafe {
        let mutex = CreateMutexW(None, true, handoff::GUARD_MUTEX);
        if windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_ALREADY_EXISTS {
            return;
        }
        let _keep = mutex;
        if RegisterHotKey(None, 1, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, VK_F12.0 as u32).is_err() {
            log("atalho de emergência Ctrl+Alt+Shift+F12 indisponível (outro programa usa)");
        }
        let restored_msg = RegisterWindowMessageW(w!("VitralNTBarraDevolvida"));
        let guard_ready_msg = RegisterWindowMessageW(handoff::GUARD_READY_MSG);
        let mut pid = pid.or_else(|| vitral_window(None).map(|(_, p)| p));
        log(&format!("vigia iniciado, acompanhando o processo {pid:?}"));
        let mut reopens: Vec<Instant> = Vec::new();
        loop {
            let Some(p) = pid else { break };
            let Ok(proc) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, p) else {
                give_back("o VitralNT não está rodando", None);
                break;
            };
            let exe = process_exe(proc);
            let Some(hung_killed) = wait_loop(proc, p, restored_msg) else {
                let _ = CloseHandle(proc);
                break;
            };
            let mut exit_code = 0u32;
            let exit_code = GetExitCodeProcess(proc, &mut exit_code).is_ok().then_some(exit_code);
            let _ = CloseHandle(proc);
            // Segurança em primeiro lugar: devolve a barra antes de a nova instância alterar o Explorer.
            let restored = give_back("o VitralNT fechou", None);
            // E as cores normais da tela, se a luz noturna tinha ficado aplicada.
            if vitral_shell::gamma::reset_if_flagged() {
                log("cores da tela devolvidas ao normal (luz noturna)");
            }
            pid = match handoff_target(restored, exit_code, handoff::load(), p) {
                Some(np) => adopt_restarted(np, guard_ready_msg),
                None => {
                    handoff::clear();
                    reopens.retain(|t| t.elapsed() < REOPEN_WINDOW);
                    let shutting_down = GetSystemMetrics(SM_SHUTTINGDOWN) != 0;
                    let code = exit_code.map(|c| format!("0x{c:08X}")).unwrap_or_else(|| "?".into());
                    if should_reopen(exit_code, hung_killed, shutting_down, reopens.len()) {
                        log(&format!("o VitralNT caiu (código {code}{}); reabrindo", if hung_killed { ", travado" } else { "" }));
                        reopens.push(Instant::now());
                        exe.as_deref().and_then(|e| reopen(e, reopens.len())).and_then(|np| adopt_restarted(np, guard_ready_msg))
                    } else {
                        if !shutting_down && (hung_killed || exit_code.is_some_and(is_crash)) {
                            log(&format!("o VitralNT caiu (código {code}), mas já foi reaberto {MAX_REOPENS} vezes em 10 min; deixo a barra do Windows"));
                        }
                        None
                    }
                }
            };
        }
        log("vigia encerrado");
    }
}

/// Espera o processo. Devolve `Some(fechado_por_travamento)` se ele terminou, `None` se o vigia deve sair.
unsafe fn wait_loop(proc: HANDLE, pid: u32, restored_msg: u32) -> Option<bool> {
    let mut hung_since: Option<Instant> = None;
    let mut force_killed = false;
    let mut emergency = false;
    unsafe {
        loop {
            let r = MsgWaitForMultipleObjects(Some(&[proc]), false, 2000, QS_ALLINPUT);
            if r == WAIT_OBJECT_0 {
                return Some(force_killed && !emergency);
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_HOTKEY {
                    log("atalho de emergência apertado");
                    emergency = true;
                    give_back("atalho de emergência", Some(proc));
                    // Avisa o Vitral para não esconder de novo; se ele não responder, fecha.
                    match vitral_window(Some(pid)) {
                        Some((h, _)) => {
                            let mut res = 0usize;
                            let ok = SendMessageTimeoutW(h, restored_msg, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 2000, Some(&mut res)).0 != 0;
                            if !ok {
                                log("o VitralNT não respondeu ao atalho; fechando o VitralNT");
                                let _ = TerminateProcess(proc, handoff::EXIT_FORCE_STOP);
                            }
                        }
                        None => {}
                    }
                }
                if msg.message == WM_QUIT {
                    return None;
                }
            }
            // Travado? (só importa se a barra estiver escondida)
            if taskbar::saved().is_some() {
                if let Some((h, _)) = vitral_window(Some(pid)) {
                    if responds(h) {
                        if hung_since.take().is_some() {
                            force_killed = false;
                            log("o VitralNT voltou a responder");
                        }
                    } else if hung_since.is_none() {
                        hung_since = Some(Instant::now());
                        // Mostra e tenta devolver a barra sem matar ainda, para o vigia interno poder reiniciar aos 15 s.
                        give_back("o VitralNT parou de responder", None);
                    } else if should_force_kill_hung(hung_since.map(|t| t.elapsed()), taskbar::saved().is_some(), force_killed) {
                        force_killed = true;
                        give_back("o VitralNT continuou sem responder", Some(proc));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_target_requires_restart_exit_code_and_matching_pid() {
        let h = handoff::Handoff { from_pid: 100, to_pid: 200 };
        assert_eq!(handoff_target(true, Some(handoff::EXIT_RESTART), Some(h), 100), Some(200));
        assert_eq!(handoff_target(false, Some(handoff::EXIT_RESTART), Some(h), 100), None);
        // Saída comum, falha de spawn ou emergência nunca adotam outro processo.
        assert_eq!(handoff_target(true, Some(0), Some(h), 100), None);
        assert_eq!(handoff_target(true, Some(handoff::EXIT_FORCE_STOP), Some(h), 100), None);
        assert_eq!(handoff_target(true, None, Some(h), 100), None);
        // Handoff ausente ou de outro processo é ignorado.
        assert_eq!(handoff_target(true, Some(handoff::EXIT_RESTART), None, 100), None);
        assert_eq!(handoff_target(true, Some(handoff::EXIT_RESTART), Some(h), 999), None);
        assert_eq!(
            handoff_target(true, Some(handoff::EXIT_RESTART), Some(handoff::Handoff { from_pid: 100, to_pid: 100 }), 100),
            None
        );
    }

    #[test]
    fn reopens_only_after_a_crash_and_within_the_limit() {
        // Quedas por erro: acesso inválido, panic (fastfail), ponto de parada.
        assert!(should_reopen(Some(0xC000_0005), false, false, 0));
        assert!(should_reopen(Some(0xC000_0409), false, false, 2));
        assert!(should_reopen(Some(0x8000_0003), false, false, 0));
        // Travado até o vigia fechar.
        assert!(should_reopen(Some(handoff::EXIT_FORCE_STOP), true, false, 0));
        // Fechado de propósito: menu Sair, Gerenciador de Tarefas, emergência, reinício interno.
        assert!(!should_reopen(Some(0), false, false, 0));
        assert!(!should_reopen(Some(1), false, false, 0));
        assert!(!should_reopen(Some(u32::MAX), false, false, 0));
        assert!(!should_reopen(Some(handoff::EXIT_FORCE_STOP), false, false, 0));
        assert!(!should_reopen(Some(handoff::EXIT_RESTART), false, false, 0));
        assert!(!should_reopen(None, false, false, 0));
        // Windows desligando ou limite de 3 em 10 min.
        assert!(!should_reopen(Some(0xC000_0005), false, true, 0));
        assert!(!should_reopen(Some(0xC000_0005), false, false, MAX_REOPENS));
    }

    #[test]
    fn force_kill_waits_for_internal_watchdog_window() {
        assert!(!should_force_kill_hung(None, true, false));
        assert!(!should_force_kill_hung(Some(Duration::from_secs(5)), true, false));
        assert!(!should_force_kill_hung(Some(Duration::from_secs(15)), true, false));
        assert!(should_force_kill_hung(Some(FORCE_KILL_AFTER), true, false));
        assert!(!should_force_kill_hung(Some(FORCE_KILL_AFTER), false, false));
        assert!(!should_force_kill_hung(Some(FORCE_KILL_AFTER), true, true));
    }
}
