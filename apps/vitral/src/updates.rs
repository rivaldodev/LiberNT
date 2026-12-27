//! Aviso de versão nova (ligado de fábrica; desliga nas Configurações). Pergunta ao GitHub uma vez por dia qual é
//! a versão publicada. Não manda nada sobre o PC ou a pessoa, não baixa e não instala.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// A resposta chegou: `take()`. wParam = 1 quando a pessoa acabou de ligar (responde sempre).
pub const WM_APP_UPDATE: u32 = WM_APP + 71;
const API: &str = "/repos/Wawrzenieck/Vitral/releases/latest";
/// Página do projeto original (o VitralNT é uma adaptação dele).
pub const PAGE: &str = "https://github.com/Wawrzenieck/Vitral";
/// O VitralNT não tem versões publicadas; as do Vitral original não servem de atualização para ele.
pub const ENABLED: bool = false;
const EVERY: i64 = 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// Há uma versão mais nova.
    New(String),
    Current,
    /// Ainda não há versão pública (o projeto está fechado).
    NotPublic,
    /// Sem internet ou resposta estranha.
    Failed,
}

static BUSY: AtomicBool = AtomicBool::new(false);
static RESULT: Mutex<Option<Answer>> = Mutex::new(None);

pub fn due(last: Option<&str>, now: i64) -> bool {
    // Relógio do PC voltou no tempo: confere de novo.
    last.and_then(|t| t.parse::<i64>().ok()).is_none_or(|t| now - t >= EVERY || now < t)
}

/// Esta versão é mais nova que a instalada?
pub fn newer(v: &str) -> bool {
    matches!((numbers(v), numbers(env!("CARGO_PKG_VERSION"))), (Some(there), Some(here)) if there > here)
}

/// Pergunta fora da thread da tela.
pub fn check(hwnd: HWND, asked: bool) {
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let h = hwnd.0 as isize;
    let run = move || {
        let a = match vitral_core::http::get_with("api.github.com", API, "VitralNT", &[("Accept", "application/vnd.github+json")], 512 * 1024) {
            Ok((status, body)) => answer(status, &body, env!("CARGO_PKG_VERSION")),
            Err(e) => {
                log::info!("versão nova: sem resposta ({e})");
                Answer::Failed
            }
        };
        log::info!("versão nova: {a:?}");
        *RESULT.lock().unwrap() = Some(a);
        BUSY.store(false, Ordering::Release);
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_UPDATE, WPARAM(asked as usize), LPARAM(0));
        }
    };
    if std::thread::Builder::new().stack_size(256 * 1024).spawn(run).is_err() {
        BUSY.store(false, Ordering::Release);
    }
}

pub fn take() -> Option<Answer> {
    RESULT.lock().unwrap().take()
}

fn answer(status: u32, body: &[u8], mine: &str) -> Answer {
    if status == 404 {
        return Answer::NotPublic;
    }
    let tag = std::str::from_utf8(body)
        .ok()
        .filter(|_| status == 200)
        .and_then(vitral_productivity::json::parse)
        .and_then(|v| v.get("tag_name").and_then(|t| t.str()).map(String::from));
    match (tag.as_deref().and_then(numbers), numbers(mine)) {
        (Some(there), Some(here)) if there > here => Answer::New(tag.unwrap().trim_start_matches(['v', 'V']).to_string()),
        (Some(_), Some(_)) => Answer::Current,
        _ => Answer::Failed,
    }
}

/// "v1.2.3" → (1, 2, 3). Outro formato não vale (nem vai para a tela).
fn numbers(v: &str) -> Option<(u32, u32, u32)> {
    let mut it = v.trim().trim_start_matches(['v', 'V']).split('.').map(|p| p.parse::<u32>().ok());
    let r = (it.next()??, it.next()??, it.next().unwrap_or(Some(0))?);
    it.next().is_none().then_some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        let a = |tag: &str| answer(200, format!(r#"{{"tag_name":"{tag}","body":"x"}}"#).as_bytes(), "0.9.10");
        assert_eq!(a("v0.10.0"), Answer::New("0.10.0".into()));
        assert_eq!(a("v0.9.10"), Answer::Current);
        assert_eq!(a("v0.9.9"), Answer::Current);
        assert_eq!(a("teste"), Answer::Failed);
        assert_eq!(answer(404, b"{}", "0.0.1"), Answer::NotPublic);
        assert_eq!(answer(200, b"<html>", "0.0.1"), Answer::Failed);
        assert_eq!(answer(500, b"", "0.0.1"), Answer::Failed);
    }

    #[test]
    fn once_a_day() {
        assert!(due(None, 100));
        assert!(!due(Some("100000"), 100_000 + EVERY - 1));
        assert!(due(Some("100000"), 100_000 + EVERY));
        assert!(due(Some("100000"), 5));
    }
}
