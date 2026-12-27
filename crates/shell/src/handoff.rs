//! Protocolo de passagem de bastão entre o vigia interno do Vitral e o `vitral-guard.exe`.
//!
//! Quando o vigia interno reinicia o Vitral, grava `reinicio.txt` com o PID antigo e o PID novo
//! e encerra com `EXIT_RESTART`. O `vitral-guard` primeiro devolve a barra de tarefas, depois
//! confirma que o PID novo está vivo e respondendo a `WM_NULL`, limpa o arquivo e envia
//! `VitralVigiaPronto` para liberar o novo ocultamento da barra.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
use windows_core::{PCWSTR, w};

/// Código de saída usado apenas quando a nova instância foi aberta e o handoff foi gravado.
pub const EXIT_RESTART: u32 = 42;
/// Código de saída para encerramento forçado, emergência ou falha ao abrir a nova instância.
pub const EXIT_FORCE_STOP: u32 = 3;
/// Mutex nomeado do `vitral-guard.exe`.
pub const GUARD_MUTEX: PCWSTR = w!("Local\\VitralNTGuard");
/// Mensagem enviada pelo `vitral-guard` à nova instância após devolver a barra e confirmar o PID.
pub const GUARD_READY_MSG: PCWSTR = w!("VitralNTVigiaPronto");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub from_pid: u32,
    pub to_pid: u32,
}

/// Arquivo de coordenação de reinício (mesma pasta do `barra.txt`).
pub fn handoff_file() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("VitralNT").join("reinicio.txt")
}

pub fn format(h: Handoff) -> String {
    format!(
        "# Passagem de bastão do reinício automático do VitralNT.\nde={}\npara={}\n",
        h.from_pid, h.to_pid
    )
}

pub fn parse(text: &str) -> Option<Handoff> {
    let mut from_pid = None;
    let mut to_pid = None;
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("de=") {
            from_pid = v.trim().parse::<u32>().ok().filter(|&p| p != 0);
        } else if let Some(v) = line.strip_prefix("para=") {
            to_pid = v.trim().parse::<u32>().ok().filter(|&p| p != 0);
        }
    }
    let (from_pid, to_pid) = (from_pid?, to_pid?);
    if from_pid == to_pid {
        return None;
    }
    Some(Handoff { from_pid, to_pid })
}

pub fn write_to(path: &Path, h: Handoff) -> bool {
    if h.from_pid == 0 || h.to_pid == 0 || h.from_pid == h.to_pid {
        return false;
    }
    if let Some(dir) = path.parent() {
        if std::fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    let tmp = path.with_extension(format!("{}.tmp", h.from_pid));
    if std::fs::write(&tmp, format(h)).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

pub fn read_from(path: &Path) -> Option<Handoff> {
    let text = std::fs::read_to_string(path).ok()?;
    parse(&text)
}

pub fn clear_at(path: &Path) {
    let _ = std::fs::remove_file(path);
}

pub fn begin(from_pid: u32, to_pid: u32) -> bool {
    write_to(&handoff_file(), Handoff { from_pid, to_pid })
}

pub fn load() -> Option<Handoff> {
    read_from(&handoff_file())
}

pub fn clear() {
    clear_at(&handoff_file());
}

/// A instância reiniciada só esconde a barra após uma confirmação positiva.
/// Falha ao escrever o arquivo ou ausência do vigia deixam a barra à mostra.
pub fn should_wait_for_guard(restart: u32, guard_ready: bool) -> bool {
    restart > 0 && !guard_ready
}

/// O `vitral-guard.exe` está rodando agora?
pub fn guard_running() -> bool {
    unsafe {
        if let Ok(h) = OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, GUARD_MUTEX) {
            let _ = CloseHandle(h);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_and_parse_roundtrip() {
        let h = Handoff { from_pid: 1234, to_pid: 5678 };
        assert_eq!(parse(&format(h)), Some(h));
    }

    #[test]
    fn parse_rejects_invalid_or_self_pid() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("de=0\npara=5678\n"), None);
        assert_eq!(parse("de=1234\npara=0\n"), None);
        assert_eq!(parse("de=1234\npara=1234\n"), None);
        assert_eq!(parse("de=abc\npara=5678\n"), None);
        assert_eq!(parse("de=1234\n"), None);
    }

    #[test]
    fn write_read_and_clear_roundtrip() {
        let dir = std::env::temp_dir().join(format!("vitral-handoff-test-{}", std::process::id()));
        let p = dir.join("reinicio.txt");
        let h = Handoff { from_pid: 100, to_pid: 200 };
        assert!(write_to(&p, h));
        assert_eq!(read_from(&p), Some(h));
        clear_at(&p);
        assert_eq!(read_from(&p), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_waits_until_the_guard_confirms() {
        assert!(should_wait_for_guard(1, false));
        assert!(should_wait_for_guard(3, false));
        assert!(!should_wait_for_guard(0, false));
        assert!(!should_wait_for_guard(1, true));
    }
}
