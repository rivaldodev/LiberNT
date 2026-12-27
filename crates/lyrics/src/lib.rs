//! Letras sincronizadas da música que está tocando.
//!
//! Busca no LRCLIB (serviço público e gratuito de letras) pelo WinHTTP, numa thread curta,
//! e guarda o resultado em `%APPDATA%\Vitral\cache\letras` — inclusive quando não acha,
//! para não perguntar de novo. Só usa a internet se o usuário deixar as letras ligadas.

use vitral_core::http;
mod json;
pub mod lrc;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub use lrc::{Line, Lyrics};

/// A busca terminou: `wparam` = número do pedido (ver [`Request::id`]).
pub const WM_APP_LYRICS: u32 = WM_APP + 6;

const HOST: &str = "lrclib.net";
const USER_AGENT: &str = concat!("VitralNT/", env!("CARGO_PKG_VERSION"), " (letras na ilha)");
const NOT_FOUND: &str = "# sem letra sincronizada\n";

#[derive(Clone, Debug)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: Duration,
}

impl Track {
    fn cache_file(&self) -> PathBuf {
        // Nome do arquivo = hash estável (FNV-1a) da música.
        let mut h: u64 = 0xcbf29ce484222325;
        let key = format!("{}\u{1f}{}\u{1f}{}", self.artist.to_lowercase(), self.title.to_lowercase(), self.duration.as_secs());
        for b in key.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        vitral_core::paths::data_dir().join("cache").join("letras").join(format!("{h:016x}.lrc"))
    }
}

/// Resultado de um pedido.
pub enum Outcome {
    Found(Arc<Lyrics>),
    NotFound,
    /// Falha de rede: tenta de novo na próxima música, sem gravar no cache.
    Failed,
}

/// Pedido em andamento. O resultado chega por [`WM_APP_LYRICS`] e é lido com [`Request::take`].
pub struct Request {
    pub id: usize,
    result: Arc<std::sync::Mutex<Option<Outcome>>>,
}

impl Request {
    pub fn take(&self) -> Option<Outcome> {
        self.result.lock().unwrap().take()
    }
}

/// Começa a buscar a letra. Lê o cache na hora; se não houver, vai à internet numa thread.
pub fn fetch(track: Track, id: usize, hwnd: HWND) -> Request {
    let result = Arc::new(std::sync::Mutex::new(None));
    let r = result.clone();
    let hwnd = hwnd.0 as isize;
    let _ = std::thread::Builder::new()
        .name("vitral-letras".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let outcome = lookup(&track);
            *r.lock().unwrap() = Some(outcome);
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_APP_LYRICS, WPARAM(id), LPARAM(0));
            }
        });
    Request { id, result }
}

fn lookup(track: &Track) -> Outcome {
    // Sem artista quase sempre é vídeo ou podcast, não música: nem pergunta.
    if track.title.trim().is_empty() || track.artist.trim().is_empty() {
        return Outcome::NotFound;
    }
    let file = track.cache_file();
    if let Ok(text) = std::fs::read_to_string(&file) {
        let l = Lyrics::parse(&text);
        log::debug!("letras: do cache ({} linhas)", l.lines.len());
        return if l.is_empty() { Outcome::NotFound } else { Outcome::Found(Arc::new(l)) };
    }
    match download(track) {
        Ok(Some(text)) => {
            let l = Lyrics::parse(&text);
            save(&file, if l.is_empty() { NOT_FOUND } else { &text });
            log::info!("letras: encontradas ({} linhas)", l.lines.len());
            if l.is_empty() { Outcome::NotFound } else { Outcome::Found(Arc::new(l)) }
        }
        Ok(None) => {
            save(&file, NOT_FOUND);
            log::info!("letras: não há letra sincronizada para esta música");
            Outcome::NotFound
        }
        Err(e) => {
            log::info!("letras: sem conexão com o LRCLIB ({e})");
            Outcome::Failed
        }
    }
}

fn save(file: &PathBuf, text: &str) {
    if let Some(d) = file.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(file, text);
}

/// Pergunta ao LRCLIB. `Ok(None)` = não tem letra sincronizada.
fn download(t: &Track) -> windows_core::Result<Option<String>> {
    let mut path = format!(
        "/api/get?artist_name={}&track_name={}",
        http::encode(&t.artist),
        http::encode(&t.title)
    );
    if !t.album.is_empty() {
        path.push_str(&format!("&album_name={}", http::encode(&t.album)));
    }
    if t.duration.as_secs() > 0 {
        path.push_str(&format!("&duration={}", t.duration.as_secs()));
    }
    let (status, body) = http::get(HOST, &path, USER_AGENT)?;
    match status {
        200 => {
            if let Some(l) = json::string_field(&String::from_utf8_lossy(&body), "syncedLyrics") {
                return Ok(Some(l));
            }
        }
        404 => {}
        _ => return Err(windows_core::Error::new(windows_core::HRESULT(0x80004005u32 as i32), format!("HTTP {status}"))),
    }
    // Sem letra sincronizada na combinação exata: busca mais solta (título + artista).
    let q = format!("/api/search?track_name={}&artist_name={}", http::encode(&t.title), http::encode(&t.artist));
    let (status, body) = http::get(HOST, &q, USER_AGENT)?;
    if status != 200 {
        return Ok(None);
    }
    Ok(json::string_field(&String::from_utf8_lossy(&body), "syncedLyrics"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vai à internet: `cargo test -p vitral-lyrics -- --ignored`.
    #[test]
    #[ignore]
    fn lrclib_online() {
        let t = Track { title: "Garota de Ipanema".into(), artist: "Tom Jobim".into(), album: String::new(), duration: Duration::ZERO };
        match download(&t) {
            Ok(Some(text)) => {
                let l = Lyrics::parse(&text);
                println!("{} linhas; primeira: {:?}", l.lines.len(), l.lines.first());
                assert!(!l.is_empty());
            }
            Ok(None) => panic!("sem letra"),
            Err(e) => panic!("rede: {e}"),
        }
    }
}
