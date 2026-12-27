//! Celular: controle remoto e troca de arquivos pela rede local, sem app no celular.
//!
//! Desligado por padrão. Ligado, abre uma única thread com um servidor HTTP mínimo
//! (std::net, sem runtime assíncrono) na porta `celular_porta` (47070). O celular abre a
//! página pelo QR Code; a chave vai na parte `#` do endereço, que nunca passa pela rede.
//! Toda conversa depois disso é cifrada e autenticada (ver `crypto.rs`). Desligado, a thread
//! termina e a porta fecha: nada fica na memória.
//!
//! Limite conhecido: a própria página (HTML/JS, sem segredo nenhum) vem por HTTP comum. Quem
//! conseguisse interceptar a rede local poderia trocá-la por outra; a alternativa seria HTTPS
//! com certificado próprio, que mostra um aviso assustador no celular.

pub mod crypto;
pub mod qr;
mod remote;
pub mod window;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crypto::{FROM_PC, FROM_PHONE, Keys};
use vitral_productivity::json::{self, Value};

pub const WM_APP_PHONE: u32 = WM_APP + 53;
pub const DEFAULT_PORT: u16 = 47070;
/// Pedaço máximo de arquivo por pedido (o celular manda e pede em partes).
const CHUNK: usize = 1 << 20;
const MAX_BODY: usize = CHUNK + 64 * 1024;
const PAGE: &str = concat!(include_str!("page/head.html"), include_str!("page/crypto.js"), include_str!("page/i18n.js"), include_str!("page/app.js"), include_str!("page/tail.html"));

/// A página no idioma do Vitral: o script de idiomas lê o `lang` do `<html>`.
fn page() -> String {
    page_in(vitral_core::i18n::current())
}

fn page_in(lang: vitral_core::i18n::Lang) -> String {
    PAGE.replacen("<html lang=\"pt-BR\">", &format!("<html lang=\"{}\">", lang.code()), 1)
}

pub enum Event {
    /// Aparelho que apareceu (endereço e nome, como "Android · Pixel 7").
    Connected(IpAddr, String),
    /// Arquivo que terminou de chegar do celular.
    Received(PathBuf),
    /// Arquivo chegando: (número do envio, nome, 0..=1000).
    Progress(u64, String, u16),
    /// Link que o celular mandou abrir no navegador do PC.
    Link(String),
    /// O celular quer saber o que está tocando, volume, brilho e apps abertos.
    WantState,
    /// Abrir o app número `i` da última lista mandada.
    Launch(usize),
    /// Janela da última lista: "focus", "min" ou "close".
    Window(isize, String),
    /// Volume (0..=100) ou mudo.
    Volume(u32),
    Mute,
    /// Brilho (0..=100).
    Brightness(u32),
    /// "screen", "sleep", "restart", "shutdown" ou "cancel".
    Power(String),
}

pub struct Phone {
    pub port: u16,
    pub url: String,
    /// Textos do PC esperando o celular buscar.
    outbox: Arc<Mutex<Vec<String>>>,
    /// Último retrato do PC (JSON) para o celular.
    state: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    events: Receiver<Event>,
}

/// A chave fica num arquivo próprio (não no config.ini, que pode ir para backups).
fn key_path() -> PathBuf {
    vitral_core::paths::data_dir().join("celular.chave")
}

pub fn load_or_create_secret() -> [u8; 32] {
    if let Ok(s) = std::fs::read_to_string(key_path())
        && let Some(v) = crypto::from_b64url(s.trim())
        && let Ok(k) = <[u8; 32]>::try_from(v.as_slice())
    {
        return k;
    }
    new_secret()
}

/// Troca a chave: o celular pareado antes deixa de funcionar.
pub fn new_secret() -> [u8; 32] {
    let k: [u8; 32] = crypto::random();
    if let Err(e) = std::fs::write(key_path(), crypto::b64url(&k)) {
        log::warn!("celular: não deu para salvar a chave: {e}");
    }
    k
}

/// Endereço IPv4 deste PC na rede local (a interface da rota padrão). Um "connect" de UDP não
/// manda nenhum pacote; só pergunta ao Windows qual interface usaria.
pub fn local_ip() -> Option<IpAddr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.168.0.1:9").or_else(|_| s.connect("10.0.0.1:9")).ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => v.is_private() || v.is_link_local() || v.is_loopback(),
        IpAddr::V6(v) => v.is_loopback() || (v.segments()[0] & 0xffc0) == 0xfe80,
    }
}

impl Phone {
    pub fn start(owner: HWND, secret: [u8; 32], port: u16) -> std::io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port)))?;
        let ip = local_ip().map_or_else(|| "127.0.0.1".to_string(), |ip| ip.to_string());
        let url = format!("http://{ip}:{port}/#{}", crypto::b64url(&secret));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, events) = channel();
        let owner = owner.0 as isize;
        let flag = stop.clone();
        let outbox = Arc::new(Mutex::new(Vec::new()));
        let out2 = outbox.clone();
        let state = Arc::new(Mutex::new(String::from("{\"ok\":true}")));
        let state2 = state.clone();
        let thread = std::thread::Builder::new().name("celular".into()).stack_size(256 * 1024).spawn(move || {
            let mut server = Server { keys: Keys::new(&secret), seen: HashMap::new(), known: Vec::new(), uploads: HashMap::new(), tx, owner, outbox: out2, state: state2, clip_ok: HashMap::new() };
            for stream in listener.incoming() {
                if flag.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let Ok(peer) = stream.peer_addr() else { continue };
                if !private(peer.ip()) {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                server.handle(stream, peer.ip());
            }
            log::info!("celular: servidor parado");
        })?;
        log::info!("celular: esperando na porta {port}");
        Ok(Self { port, url, outbox, state, stop, thread: Some(thread), events })
    }

    /// Guarda um texto para o celular buscar (a página confere a cada 3 s enquanto aberta).
    pub fn send_text(&self, s: &str) {
        let mut o = self.outbox.lock().unwrap();
        if o.len() < 50 {
            o.push(s.chars().take(20_000).collect());
        }
    }

    /// Novo retrato do PC (JSON com "ok":true) para o celular.
    pub fn set_state(&self, json: String) {
        *self.state.lock().unwrap() = json;
    }

    /// Endereço sem a chave, para mostrar na tela.
    pub fn public_url(&self) -> &str {
        self.url.split('#').next().unwrap_or(&self.url)
    }

    pub fn take_events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Acorda o accept() bloqueado.
        let _ = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], self.port)), Duration::from_millis(300));
        if let Some(t) = self.thread.take() {
            let end = Instant::now() + Duration::from_secs(3);
            while !t.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct Upload {
    path: PathBuf,
    written: u64,
    total: u64,
    /// Número do envio (para a ilha) e o último progresso avisado.
    task: u64,
    shown: u16,
}

struct Server {
    keys: Keys,
    /// Nonces já usados (barra a repetição de um pedido gravado).
    seen: HashMap<[u8; 12], Instant>,
    known: Vec<IpAddr>,
    uploads: HashMap<String, Upload>,
    tx: Sender<Event>,
    owner: isize,
    outbox: Arc<Mutex<Vec<String>>>,
    state: Arc<Mutex<String>>,
    /// Até quando cada aparelho pode pegar a área de transferência do PC sem perguntar.
    clip_ok: HashMap<IpAddr, Instant>,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Texto JSON com as aspas e escapes.
pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Envelope dentro da cifra: tamanho do JSON (u32, little-endian) + JSON + bytes.
fn pack(json: &str, bytes: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(4 + json.len() + bytes.len());
    v.extend_from_slice(&(json.len() as u32).to_le_bytes());
    v.extend_from_slice(json.as_bytes());
    v.extend_from_slice(bytes);
    v
}

fn unpack(plain: &[u8]) -> Option<(Value, &[u8])> {
    let n = u32::from_le_bytes(plain.get(..4)?.try_into().ok()?) as usize;
    let text = std::str::from_utf8(plain.get(4..4 + n)?).ok()?;
    Some((json::parse(text)?, &plain[4 + n..]))
}

impl Server {
    fn notify(&self, e: Event) {
        let _ = self.tx.send(e);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.owner as *mut _)), WM_APP_PHONE, WPARAM(0), LPARAM(0));
        }
    }

    fn handle(&mut self, mut stream: TcpStream, ip: IpAddr) {
        let Some((method, path, body)) = read_request(&mut stream) else {
            let _ = respond(&mut stream, "400 Bad Request", "text/plain", b"");
            return;
        };
        let _ = match (method.as_str(), path.as_str()) {
            ("GET", "/") | ("GET", "/index.html") => respond(&mut stream, "200 OK", "text/html; charset=utf-8", page().as_bytes()),
            ("POST", "/api") => match self.api(&body, ip) {
                Some(reply) => respond(&mut stream, "200 OK", "application/octet-stream", &self.keys.seal(FROM_PC, &reply)),
                None => respond(&mut stream, "403 Forbidden", "text/plain", b""),
            },
            _ => respond(&mut stream, "404 Not Found", "text/plain", b""),
        };
        let _ = stream.shutdown(Shutdown::Both);
    }

    fn api(&mut self, body: &[u8], ip: IpAddr) -> Option<Vec<u8>> {
        let (nonce, plain) = self.keys.open(FROM_PHONE, body)?;
        let now = Instant::now();
        if self.seen.len() > 4096 {
            self.seen.retain(|_, t| now.duration_since(*t) < Duration::from_secs(15 * 60));
        }
        if self.seen.insert(nonce, now).is_some() {
            log::warn!("celular: pedido repetido recusado");
            return None;
        }
        let (req, bytes) = unpack(&plain)?;
        let op = req.get("op").and_then(Value::str).unwrap_or("");
        // Pedidos com mais de 10 minutos de diferença do relógio do PC são recusados
        // (o "hello" ensina ao celular a hora do PC).
        if op != "hello" {
            let t = req.get("t").and_then(Value::num).unwrap_or(0.0) as i64;
            if (t - now_ms() as i64).abs() > 10 * 60 * 1000 {
                log::warn!("celular: pedido fora de hora recusado");
                return None;
            }
        }
        if !self.known.contains(&ip) {
            self.known.push(ip);
            let dev: String = req.get("dev").and_then(Value::str).unwrap_or("").chars().filter(|c| !c.is_control()).take(40).collect();
            log::info!("celular: aparelho {ip} conectado");
            self.notify(Event::Connected(ip, dev));
        }
        let num = |k: &str| req.get(k).and_then(Value::num).unwrap_or(0.0);
        let text = |k: &str| req.get(k).and_then(Value::str).unwrap_or("").to_string();
        let ok = || pack("{\"ok\":true}", &[]);
        Some(match op {
            "hello" => pack(&format!("{{\"ok\":true,\"name\":{},\"time\":{}}}", esc(&remote::computer_name()), now_ms()), &[]),
            "key" => {
                remote::key(&text("k"));
                ok()
            }
            "move" => {
                remote::mouse_move(num("dx") as i32, num("dy") as i32);
                ok()
            }
            "click" => {
                remote::click(&text("b"));
                ok()
            }
            "scroll" => {
                remote::scroll(num("dy") as i32);
                remote::hscroll(num("dx") as i32);
                ok()
            }
            "state" => {
                // Responde com o último retrato e pede um novo (o celular pergunta a cada 2 s).
                self.notify(Event::WantState);
                pack(&self.state.lock().unwrap().clone(), &[])
            }
            "launch" => {
                self.notify(Event::Launch(num("i") as usize));
                ok()
            }
            "win" => {
                self.notify(Event::Window(num("h") as isize, text("a")));
                ok()
            }
            "vol" => {
                self.notify(Event::Volume(num("v").clamp(0.0, 100.0) as u32));
                ok()
            }
            "mute" => {
                self.notify(Event::Mute);
                ok()
            }
            "bright" => {
                self.notify(Event::Brightness(num("v").clamp(0.0, 100.0) as u32));
                ok()
            }
            "power" => {
                let k = text("k");
                if matches!(k.as_str(), "screen" | "sleep" | "restart" | "shutdown" | "cancel") {
                    log::info!("celular: energia: {k}");
                    self.notify(Event::Power(k));
                }
                ok()
            }
            "type" => {
                remote::type_text(&text("s"));
                ok()
            }
            "setclip" => pack(&format!("{{\"ok\":{}}}", remote::set_clipboard(&text("s"))), &[]),
            "getclip" => {
                if self.allow_clipboard(ip) {
                    pack(&format!("{{\"ok\":true,\"s\":{}}}", esc(&remote::clipboard().unwrap_or_default())), &[])
                } else {
                    pack("{\"ok\":false,\"denied\":true}", &[])
                }
            }
            "link" => {
                let url = text("u");
                let url = url.trim();
                let ok = (url.starts_with("https://") || url.starts_with("http://")) && url.len() < 4096 && !url.contains(char::is_whitespace);
                if ok {
                    self.notify(Event::Link(url.to_string()));
                }
                pack(&format!("{{\"ok\":{ok}}}"), &[])
            }
            "inbox" => {
                let items: Vec<String> = std::mem::take(&mut *self.outbox.lock().unwrap());
                let list: Vec<String> = items.iter().map(|s| esc(s)).collect();
                pack(&format!("{{\"ok\":true,\"items\":[{}]}}", list.join(",")), &[])
            }
            "files" => pack(&files_json(), &[]),
            "get" => {
                let i = num("i") as usize;
                let off = num("off") as u64;
                let data = shelf_files().get(i).and_then(|p| read_chunk(p, off)).unwrap_or_default();
                pack("{\"ok\":true}", &data)
            }
            "put" => pack(&format!("{{\"ok\":{}}}", self.put(&req, bytes)), &[]),
            _ => pack("{\"ok\":false}", &[]),
        })
    }

    /// O celular quer o texto copiado no PC: pergunta na tela (a resposta vale 10 minutos).
    fn allow_clipboard(&mut self, ip: IpAddr) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MessageBoxW};
        let now = Instant::now();
        if self.clip_ok.get(&ip).is_some_and(|t| *t > now) {
            return true;
        }
        let text = crate::text::trf("O celular ({}) quer pegar o texto copiado neste computador. Permitir por 10 minutos?", &ip.to_string());
        let title = vitral_core::i18n::tr("VitralNT — celular");
        let answer = unsafe {
            MessageBoxW(None, &windows::core::HSTRING::from(text), &windows::core::HSTRING::from(title.as_ref()), MB_YESNO | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND)
        };
        let ok = answer == IDYES;
        log::info!("celular: pedido da área de transferência {}", if ok { "permitido" } else { "recusado" });
        if ok {
            self.clip_ok.insert(ip, now + Duration::from_secs(600));
        }
        ok
    }

    /// Recebe um pedaço de arquivo do celular, em ordem.
    fn put(&mut self, req: &Value, bytes: &[u8]) -> bool {
        let id = req.get("id").and_then(Value::str).unwrap_or("").to_string();
        let off = req.get("off").and_then(Value::num).unwrap_or(-1.0);
        let total = req.get("total").and_then(Value::num).unwrap_or(-1.0);
        let name = req.get("name").and_then(Value::str).unwrap_or("arquivo");
        if id.is_empty() || id.len() > 40 || off < 0.0 || total < 0.0 || total > 64.0 * 1024.0 * 1024.0 * 1024.0 {
            return false;
        }
        if off == 0.0 {
            let Some(path) = unique_path(&received_dir_for(name), name) else { return false };
            if std::fs::File::create(&path).is_err() {
                return false;
            }
            self.uploads.retain(|_, u| u.written < u.total);
            let task = now_ms();
            self.uploads.insert(id.clone(), Upload { path, written: 0, total: total as u64, task, shown: 0 });
        }
        let Some(u) = self.uploads.get_mut(&id) else { return false };
        if u.written != off as u64 || u.written + bytes.len() as u64 > u.total {
            return false;
        }
        let ok = std::fs::OpenOptions::new().append(true).open(&u.path).and_then(|mut f| f.write_all(bytes)).is_ok();
        if !ok {
            return false;
        }
        u.written += bytes.len() as u64;
        // Progresso na ilha para arquivos grandes (de 5% em 5%).
        let mut progress = None;
        if u.total > 4 * CHUNK as u64 && u.written < u.total {
            let permille = (u.written * 1000 / u.total.max(1)) as u16;
            if permille >= u.shown + 50 {
                u.shown = permille;
                progress = Some((u.task, u.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), permille));
            }
        }
        if let Some((task, name, permille)) = progress {
            self.notify(Event::Progress(task, name, permille));
        }
        let Some(u) = self.uploads.get_mut(&id) else { return false };
        if u.written == u.total {
            let path = u.path.clone();
            self.uploads.remove(&id);
            log::info!("celular: recebido {}", path.display());
            self.notify(Event::Received(path));
        }
        true
    }
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
    };
    let head = std::str::from_utf8(&buf[..head_end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.split('?').next()?.to_string();
    let len = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        return None;
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    Some((method, path, body))
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\
         Referrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; img-src data: blob:\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

/// Arquivos da prateleira (o que o PC oferece ao celular).
fn shelf_files() -> Vec<PathBuf> {
    std::fs::read_to_string(vitral_core::paths::data_dir().join("prateleira.txt"))
        .unwrap_or_default()
        .lines()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .collect()
}

fn files_json() -> String {
    let items: Vec<String> = shelf_files()
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let size = std::fs::metadata(p).map_or(0, |m| m.len());
            format!("{{\"i\":{i},\"name\":{},\"size\":{size}}}", esc(&name))
        })
        .collect();
    format!("{{\"ok\":true,\"files\":[{}]}}", items.join(","))
}

fn read_chunk(path: &Path, off: u64) -> Option<Vec<u8>> {
    use std::io::Seek;
    let mut f = std::fs::File::open(path).ok()?;
    f.seek(std::io::SeekFrom::Start(off)).ok()?;
    let mut data = vec![0u8; CHUNK];
    let mut n = 0;
    while n < CHUNK {
        match f.read(&mut data[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return None,
        }
    }
    data.truncate(n);
    Some(data)
}

/// Downloads\Vitral (celular).
pub fn received_dir() -> PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let base = unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) }
        .ok()
        .and_then(|p| unsafe {
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            s
        })
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let dir = base.join("VitralNT (celular)");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Fotos e vídeos vão para Imagens › Vitral (celular); o resto para Downloads.
pub fn received_dir_for(name: &str) -> PathBuf {
    let ext = Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    let media = ["jpg", "jpeg", "png", "heic", "heif", "webp", "gif", "dng", "mp4", "mov", "3gp", "m4v"].contains(&ext.as_str());
    if !media {
        return received_dir();
    }
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let base = unsafe { SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None) }.ok().and_then(|p| unsafe {
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    });
    let Some(base) = base else { return received_dir() };
    let dir = PathBuf::from(base).join("VitralNT (celular)");
    if std::fs::create_dir_all(&dir).is_err() {
        return received_dir();
    }
    dir
}

/// Nome seguro (sem pastas nem caracteres proibidos) e que não sobrescreve nada.
fn unique_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let clean: String = name
        .chars()
        .map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c })
        .collect::<String>()
        .trim()
        .trim_matches('.')
        .chars()
        .take(120)
        .collect();
    let clean = if clean.is_empty() { "arquivo".to_string() } else { clean };
    let p = Path::new(&clean);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| clean.clone());
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    (1..1000).map(|n| if n == 1 { dir.join(&clean) } else { dir.join(format!("{stem} ({n}){ext}")) }).find(|p| !p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_follows_the_language() {
        assert_eq!(PAGE.matches("<html lang=\"pt-BR\">").count(), 1);
        assert!(page_in(vitral_core::i18n::Lang::Ja).contains("<html lang=\"ja\">"));
    }

    #[test]
    fn safe_names() {
        let dir = std::env::temp_dir().join("vitral-teste-celular");
        let _ = std::fs::create_dir_all(&dir);
        let p = unique_path(&dir, "..\\..\\Windows\\system.ini").unwrap();
        assert_eq!(p.parent().unwrap(), dir);
        assert!(!p.file_name().unwrap().to_string_lossy().contains('\\'));
        let p = unique_path(&dir, "foto.jpg").unwrap();
        std::fs::write(&p, b"x").unwrap();
        assert_eq!(unique_path(&dir, "foto.jpg").unwrap().file_name().unwrap(), "foto (2).jpg");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn envelope() {
        let v = pack("{\"op\":\"x\",\"n\":3}", b"abc");
        let (j, b) = unpack(&v).unwrap();
        assert_eq!(j.get("op").and_then(Value::str), Some("x"));
        assert_eq!(b, b"abc");
        assert_eq!(esc("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
    }

    #[test]
    fn only_local_network() {
        assert!(private("192.168.1.5".parse().unwrap()));
        assert!(private("10.0.0.2".parse().unwrap()));
        assert!(!private("8.8.8.8".parse().unwrap()));
    }
}
