//! Uso das IAs de programação: quanto da sessão (5 h) e da semana já foi gasto e quando renova.
//!
//! Fontes (só leitura, sem internet):
//! - **ChatGPT**: desde dez/2026 o ChatGPT e o Codex gastam do mesmo saldo. Com a consulta ligada e o
//!   Codex CLI oficial instalado, pergunta na hora (`codex app-server` → `account/rateLimits/read`, o
//!   próprio Codex fala com a OpenAI com o login dele; no máximo a cada 3 min). Senão, lê o que o
//!   Codex grava nos arquivos da sessão
//!   (`%USERPROFILE%\.codex\sessions\AAAA\MM\DD\rollout-*.jsonl`), no campo `rate_limits`.
//!   Os números são os da última vez que o Codex foi usado.
//! - **Claude**: só se o usuário ligar (usa a internet): pergunta ao servidor da Anthropic com o
//!   login que o Claude Code já guardou em `%USERPROFILE%\.claude\.credentials.json`. O login
//!   nunca é gravado em log nem sai do PC para outro lugar. No máximo uma consulta a cada 3 min.
//! - **Gemini / Antigravity**: só se o usuário ligar (usa a internet): roda o Antigravity CLI
//!   oficial (`agy usage --json`, escondido), que pergunta ao Google com o login dele. O Vitral
//!   não lê o login. No máximo uma consulta a cada 3 min. Dois grupos: modelos Gemini e os
//!   outros modelos do Antigravity (Claude e GPT), cada um com 5 h e semana.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::json::{self, Value};

/// Uma janela de limite (sessão de 5 h ou semana).
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    /// 0–100.
    pub used: f32,
    /// Quando renova (segundos desde 1970, UTC).
    pub resets_at: i64,
    /// Duração da janela em minutos (300 = 5 h, 10080 = semana).
    pub minutes: u32,
}

impl Window {
    /// Uso agora: se a janela já renovou desde a leitura, volta a zero.
    pub fn used_now(&self, now: i64) -> f32 {
        if now >= self.resets_at { 0.0 } else { self.used.clamp(0.0, 100.0) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Dados lidos.
    Ok,
    /// O programa não foi encontrado neste PC.
    NotInstalled,
    /// Instalado, mas ainda sem números (ex.: nunca usado).
    NoData,
    /// Precisa de uma autorização sua (ex.: consultar o servidor com o seu login).
    NeedsPermission,
    /// Ainda não há como ler (sem fonte de dados conhecida).
    Unsupported,
    /// O login guardado venceu (abrir o programa renova).
    Expired,
    /// Sem internet ou o servidor não respondeu (mostra os últimos números, se houver).
    Offline,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub provider: &'static str,
    pub plan: Option<String>,
    pub session: Option<Window>,
    pub week: Option<Window>,
    /// Quando os números foram gravados (segundos desde 1970).
    pub sampled_at: i64,
    pub status: Status,
}

impl Usage {
    fn empty(provider: &'static str, status: Status) -> Self {
        Self { provider, plan: None, session: None, week: None, sampled_at: 0, status }
    }
    /// O maior uso agora entre sessão e semana (para o indicador da barra).
    pub fn peak(&self, now: i64) -> Option<f32> {
        [&self.session, &self.week].into_iter().flatten().map(|w| w.used_now(now)).reduce(f32::max)
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(PathBuf::from)
}

/// Lê tudo o que dá agora (chamar fora da interface: mexe em arquivos e, se ligado, na rede).
pub fn read_all(claude_online: bool, gemini_online: bool, chatgpt_online: bool) -> Vec<Usage> {
    let h = home();
    // Claude (internet) e Antigravity (programa à parte) demoram alguns segundos cada: rodam ao
    // mesmo tempo, para a primeira leitura não esperar a soma dos dois.
    let (codex_u, claude_u, gemini_u) = std::thread::scope(|sc| {
        let hc = h.clone();
        let claude_t = std::thread::Builder::new().stack_size(256 * 1024).spawn_scoped(sc, move || {
            let t = std::time::Instant::now();
            let u = match hc.as_deref() {
                Some(h) if h.join(".claude").is_dir() => claude(h, claude_online),
                _ => Usage::empty("Claude", Status::NotInstalled),
            };
            if t.elapsed().as_secs() >= 5 {
                log::info!("uso do Claude: leitura levou {} s", t.elapsed().as_secs());
            }
            u
        });
        let hg = h.clone();
        let gemini = move || {
            let t = std::time::Instant::now();
            let installed = hg.as_deref().is_some_and(|h| h.join(".gemini").is_dir()) || agy_cli().is_some();
            let v = if !installed {
                vec![Usage::empty(GEMINI, Status::NotInstalled)]
            } else if agy_cli().is_none() {
                vec![Usage::empty(GEMINI, Status::Unsupported)]
            } else {
                antigravity(gemini_online)
            };
            if t.elapsed().as_secs() >= 5 {
                log::info!("uso do Antigravity: leitura levou {} s", t.elapsed().as_secs());
            }
            v
        };
        let codex_u = h.as_deref().map(codex).unwrap_or_else(|| Usage::empty("ChatGPT", Status::NotInstalled));
        // Ao vivo pelo Codex CLI; o plano e o resto vêm do arquivo quando faltarem.
        let codex_u = match chatgpt_live(chatgpt_online) {
            Some(mut live) => {
                if live.plan.is_none() {
                    live.plan = codex_u.plan.clone();
                }
                live
            }
            None => codex_u,
        };
        let gemini_u = gemini();
        let claude_u = match claude_t {
            Ok(t) => t.join().unwrap_or_else(|_| Usage::empty("Claude", Status::Offline)),
            Err(_) => Usage::empty("Claude", Status::Offline),
        };
        (codex_u, claude_u, gemini_u)
    });
    let mut v = vec![codex_u, claude_u];
    v.extend(gemini_u);
    v
}

// ---------- limites, ritmo e urgência ----------

/// Um limite de uma IA (sessão ou semana), para a lista por urgência e a barra.
#[derive(Clone, Debug, PartialEq)]
pub struct Metric {
    /// Identificador estável ("codex.sessao"), para fixar e ocultar.
    pub key: String,
    pub provider: &'static str,
    /// Nome curto para a barra ("Codex").
    pub short: &'static str,
    /// "Sessão (5 h)" ou "Semana".
    pub label: &'static str,
    /// Marca curta para a barra ("5h", "sem").
    pub tag: &'static str,
    pub win: Window,
    pub sampled_at: i64,
}

/// Previsão no ritmo de uso atual.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pace {
    /// Uso previsto quando a janela renovar (pode passar de 100).
    pub at_reset: f32,
    /// Quando acaba, se acabar antes de renovar.
    pub runs_out_at: Option<i64>,
}

fn short_name(provider: &str) -> &'static str {
    // Os dois grupos do Antigravity (modelos Gemini e modelos Claude/GPT) ficam num cartão só.
    if provider == AG_OTHERS || provider == GEMINI {
        "Antigravity"
    } else if provider.contains("ChatGPT") || provider.contains("Codex") {
        "ChatGPT"
    } else if provider.contains("Claude") {
        "Claude"
    } else if provider.contains("Gemini") {
        "Gemini"
    } else {
        "IA"
    }
}

impl Metric {
    pub fn used(&self, now: i64) -> f32 {
        self.win.used_now(now)
    }

    pub fn left(&self, now: i64) -> f32 {
        100.0 - self.used(now)
    }

    fn seconds(&self) -> i64 {
        match self.win.minutes {
            0 if self.tag == "5h" => 5 * 3600,
            0 => 7 * 86_400,
            m => m as i64 * 60,
        }
    }

    /// Previsão pelo ritmo desde o começo da janela (None: começo cedo demais para prever).
    pub fn pace(&self, now: i64) -> Option<Pace> {
        if now >= self.win.resets_at {
            return None;
        }
        let dur = self.seconds();
        let start = self.win.resets_at - dur;
        // Renovação mais longe que o tamanho da janela (dado estranho ou relógio errado): sem previsão.
        if start > now {
            return None;
        }
        let t = if self.sampled_at > 0 { self.sampled_at.clamp(start, now) } else { now };
        let elapsed = t - start;
        let used = self.win.used;
        if elapsed < dur / 20 || used < 1.0 {
            return None;
        }
        let rate = used / elapsed as f32;
        let at_reset = used + rate * (self.win.resets_at - t) as f32;
        let runs_out_at = (at_reset > 100.0 && used < 100.0).then(|| t + ((100.0 - used) / rate) as i64);
        Some(Pace { at_reset, runs_out_at: if used >= 100.0 { Some(t) } else { runs_out_at } })
    }

    /// Para ordenar: acaba antes primeiro; depois o que tem menos sobrando.
    fn urgency(&self, now: i64) -> (i64, i64) {
        let out = self.pace(now).and_then(|p| p.runs_out_at).unwrap_or(i64::MAX);
        (out, (self.left(now) * 10.0) as i64)
    }
}

/// Todos os limites com números, do mais urgente para o menos.
pub fn metrics(v: &[Usage], now: i64) -> Vec<Metric> {
    let mut m = Vec::new();
    for u in v.iter().filter(|u| u.status == Status::Ok) {
        let short = short_name(u.provider);
        // ChatGPT: os dois limites que a OpenAI informa são os do Codex (o do chat só aparece no ChatGPT).
        let (sl, wl, sub) = match u.provider {
            GEMINI => ("Modelos Gemini (5 h)", "Modelos Gemini (semana)", "gemini_"),
            AG_OTHERS => ("Outros modelos (5 h)", "Outros modelos (semana)", ""),
            _ if short == "ChatGPT" => ("Codex (5 h)", "Semanal", ""),
            _ => ("Sessão (5 h)", "Semana", ""),
        };
        for (w, label, tag, k) in [(&u.session, sl, "5h", "sessao"), (&u.week, wl, "sem", "semana")] {
            if let Some(w) = w {
                m.push(Metric {
                    key: format!("{}.{sub}{k}", short.to_lowercase()),
                    provider: u.provider,
                    short,
                    label,
                    tag,
                    win: w.clone(),
                    sampled_at: u.sampled_at,
                });
            }
        }
    }
    m.sort_by_key(|x| x.urgency(now));
    m
}

/// Uma IA com os limites dela juntos (sessão e semana), para um cartão e uma ficha só.
#[derive(Clone, Debug)]
pub struct Group {
    /// Identificador estável ("codex"), para fixar e ocultar.
    pub key: String,
    pub provider: &'static str,
    pub short: &'static str,
    /// Sessão (5 h) antes da semana.
    pub metrics: Vec<Metric>,
}

/// Uma entrada por IA, da que acaba antes para a que acaba depois.
pub fn groups(v: &[Usage], now: i64) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    for m in metrics(v, now) {
        match out.iter_mut().find(|g| g.short == m.short) {
            Some(g) => g.metrics.push(m),
            None => out.push(Group { key: m.short.to_lowercase(), provider: m.provider, short: m.short, metrics: vec![m] }),
        }
    }
    for g in &mut out {
        // Antigravity: primeiro os modelos Gemini, depois Claude e GPT; em cada um, 5 h e semana.
        g.metrics.sort_by_key(|m| (m.provider == AG_OTHERS, m.tag != "5h"));
    }
    out
}

/// A IA de um limite: "codex.semana" → "codex" (também aceita "codex").
pub fn group_key(key: &str) -> &str {
    key.split('.').next().unwrap_or(key)
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// O uso em JSON (para o comando `vitral --uso-ias` e scripts).
pub fn to_json(v: &[Usage], now: i64) -> String {
    let mut items = Vec::new();
    for m in metrics(v, now) {
        let pace = m.pace(now);
        let opt = |x: Option<i64>| x.map_or("null".to_string(), |v| v.to_string());
        items.push(format!(
            "{{\"provider\":{},\"limit\":{},\"used_percent\":{:.1},\"left_percent\":{:.1},\"resets_at\":{},\"projected_at_reset\":{},\"runs_out_at\":{},\"sampled_at\":{}}}",
            json_str(m.provider),
            json_str(m.key.split('.').nth(1).unwrap_or("")),
            m.used(now),
            m.left(now),
            m.win.resets_at,
            pace.map_or("null".to_string(), |p| format!("{:.1}", p.at_reset)),
            opt(pace.and_then(|p| p.runs_out_at)),
            m.sampled_at,
        ));
    }
    let missing: Vec<String> = v
        .iter()
        .filter(|u| u.status != Status::Ok)
        .map(|u| format!("{{\"provider\":{},\"status\":{}}}", json_str(u.provider), json_str(&format!("{:?}", u.status))))
        .collect();
    format!("{{\"limits\":[{}],\"without_numbers\":[{}]}}", items.join(","), missing.join(","))
}

// ---------- Codex ----------

fn codex(home: &Path) -> Usage {
    const NAME: &str = "ChatGPT";
    let dir = home.join(".codex").join("sessions");
    if !dir.is_dir() {
        return Usage::empty(NAME, Status::NotInstalled);
    }
    // A sessão aberta nem sempre grava os limites; as antigas vão para "archived_sessions".
    let mtime_of = |p: &PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut files = newest_files(&dir, 8);
    let archived = home.join(".codex").join("archived_sessions");
    files.extend(newest_files(&archived, 8));
    files.extend(
        std::fs::read_dir(&archived)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl")),
    );
    files.sort_by_key(|p| std::cmp::Reverse(mtime_of(p)));
    for f in files.into_iter().take(12) {
        let Some(tail) = read_tail(&f, 512 * 1024) else { continue };
        let mtime = std::fs::metadata(&f)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        if let Some(mut u) = parse_codex_tail(&tail) {
            u.sampled_at = mtime;
            return u;
        }
    }
    Usage::empty(NAME, Status::NoData)
}

/// Acha o último `rate_limits` preenchido num pedaço do arquivo de sessão.
pub fn parse_codex_tail(tail: &str) -> Option<Usage> {
    for line in tail.lines().rev() {
        if !line.contains("\"rate_limits\":{") {
            continue;
        }
        let Some(v) = json::parse(line) else { continue };
        let Some(rl) = find_key(&v, "rate_limits") else { continue };
        let win = |k: &str| -> Option<Window> {
            let w = rl.get(k)?;
            Some(Window {
                used: w.get("used_percent")?.num()? as f32,
                resets_at: w.get("resets_at")?.num()? as i64,
                minutes: w.get("window_minutes").and_then(|m| m.num()).unwrap_or(0.0) as u32,
            })
        };
        let (a, b) = (win("primary"), win("secondary"));
        if a.is_none() && b.is_none() {
            continue;
        }
        // A janela mais curta é a sessão; a mais longa, a semana.
        let (session, week) = match (&a, &b) {
            (Some(x), Some(y)) if x.minutes > y.minutes => (b, a),
            _ => (a, b),
        };
        let plan = rl.get("plan_type").and_then(|p| p.str()).map(capitalize);
        return Some(Usage { provider: "ChatGPT", plan, session, week, sampled_at: 0, status: Status::Ok });
    }
    None
}

// ---------- Claude ----------

const CLAUDE_EVERY: i64 = 180;

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn claude(home: &Path, online: bool) -> Usage {
    use std::sync::Mutex;
    static LAST: Mutex<Option<(i64, Usage)>> = Mutex::new(None);
    if !online {
        *LAST.lock().unwrap() = None;
        return Usage::empty("Claude", Status::NeedsPermission);
    }
    let now = now_unix();
    if let Some((t, u)) = LAST.lock().unwrap().as_ref() {
        // Sem login válido não há consulta na internet: relê o arquivo logo, porque o
        // Claude Code pode renovar o login a qualquer momento.
        let every = if matches!(u.status, Status::Ok | Status::Offline) { CLAUDE_EVERY } else { 10 };
        if now - t < every {
            return u.clone();
        }
    }
    let Some(creds) = std::fs::read_to_string(home.join(".claude").join(".credentials.json")).ok().and_then(|t| json::parse(&t)) else {
        return Usage::empty("Claude", Status::NoData);
    };
    let Some(o) = creds.get("claudeAiOauth") else { return Usage::empty("Claude", Status::NoData) };
    let plan = o.get("subscriptionType").and_then(|p| p.str()).map(capitalize);
    let expires = o.get("expiresAt").and_then(|e| e.num()).map_or(0, |ms| (ms / 1000.0) as i64);
    let token = o.get("accessToken").and_then(|t| t.str()).unwrap_or_default();
    // Sem leitura nesta abertura: usa a última guardada em disco (o servidor pode recusar
    // consultas seguidas com 429, e o Claude não pode sumir da barra por isso).
    let previous = LAST.lock().unwrap().as_ref().map(|(_, u)| u.clone()).or_else(|| load_claude_cache(now));
    let keep_old = |st: Status| -> Usage {
        match previous.clone() {
            Some(mut u) if u.session.is_some() || u.week.is_some() => {
                u.status = Status::Ok;
                u
            }
            _ => Usage { plan: plan.clone(), ..Usage::empty("Claude", st) },
        }
    };
    let u = if token.is_empty() {
        Usage::empty("Claude", Status::NoData)
    } else if expires > 0 && expires <= now {
        renew_claude_login(now);
        keep_old(Status::Expired)
    } else {
        let auth = format!("Bearer {token}");
        match vitral_core::http::get_with(
            "api.anthropic.com",
            "/api/oauth/usage",
            "VitralNT",
            &[("Authorization", &auth), ("anthropic-beta", "oauth-2025-04-20"), ("Accept", "application/json")],
            256 * 1024,
        ) {
            Ok((200, body)) => match parse_claude(&String::from_utf8_lossy(&body)) {
                Some((session, week)) => {
                    let u = Usage { provider: "Claude", plan: plan.clone(), session, week, sampled_at: now, status: Status::Ok };
                    save_claude_cache(&u);
                    u
                }
                None => keep_old(Status::Offline),
            },
            Ok((401 | 403, _)) => keep_old(Status::Expired),
            Ok((st, _)) => {
                log::info!("uso do Claude: servidor respondeu {st}");
                keep_old(Status::Offline)
            }
            Err(_) => keep_old(Status::Offline),
        }
    };
    *LAST.lock().unwrap() = Some((now, u.clone()));
    u
}

/// Arquivo com a última leitura do Claude (só os números e o plano; nunca o login).
fn claude_cache_path() -> PathBuf {
    vitral_core::paths::data_dir().join("uso-claude.txt")
}

fn save_claude_cache(u: &Usage) {
    let w = |w: &Option<Window>| w.as_ref().map_or("-".to_string(), |w| format!("{} {} {}", w.used, w.resets_at, w.minutes));
    let text = format!("{}\n{}\n{}\n{}\n", u.sampled_at, u.plan.as_deref().unwrap_or(""), w(&u.session), w(&u.week));
    let _ = std::fs::write(claude_cache_path(), text);
}

fn load_claude_cache(now: i64) -> Option<Usage> {
    parse_claude_cache(&std::fs::read_to_string(claude_cache_path()).ok()?, now)
}

/// Lê o arquivo guardado; vale por até um dia (depois disso os números já não dizem nada).
fn parse_claude_cache(text: &str, now: i64) -> Option<Usage> {
    let mut l = text.lines();
    let sampled_at: i64 = l.next()?.trim().parse().ok()?;
    if now - sampled_at > 86_400 || sampled_at > now + 60 {
        return None;
    }
    let plan = l.next().map(str::trim).filter(|p| !p.is_empty()).map(String::from);
    let win = |s: Option<&str>| -> Option<Window> {
        let mut p = s?.split_whitespace();
        Some(Window { used: p.next()?.parse().ok()?, resets_at: p.next()?.parse().ok()?, minutes: p.next()?.parse().ok()? })
    };
    let (session, week) = (win(l.next()), win(l.next()));
    (session.is_some() || week.is_some()).then(|| Usage { provider: "Claude", plan, session, week, sampled_at, status: Status::Ok })
}

// ---------- Gemini / Antigravity ----------

/// Nome dos modelos Gemini no Antigravity.
pub const GEMINI: &str = "Gemini / Antigravity";
/// Os outros modelos do Antigravity (Claude e GPT), que têm o próprio limite.
pub const AG_OTHERS: &str = "Antigravity (Claude e GPT)";

/// O Antigravity CLI (`agy`), se estiver instalado.
pub fn agy_cli() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("agy").join("bin").join("agy.exe")).filter(|p| p.is_file()) {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join("agy.exe")).find(|p| p.is_file())
}

fn antigravity(online: bool) -> Vec<Usage> {
    use std::sync::Mutex;
    static LAST: Mutex<Option<(i64, Vec<Usage>)>> = Mutex::new(None);
    if !online {
        *LAST.lock().unwrap() = None;
        return vec![Usage::empty(GEMINI, Status::NeedsPermission)];
    }
    let now = now_unix();
    if let Some((t, v)) = LAST.lock().unwrap().as_ref() {
        let ok = v.iter().all(|u| matches!(u.status, Status::Ok | Status::Offline));
        if now - t < if ok { CLAUDE_EVERY } else { 15 } {
            return v.clone();
        }
    }
    let previous = LAST.lock().unwrap().as_ref().map(|(_, v)| v.clone());
    let v = match agy_cli().and_then(|exe| run_hidden(&exe, &["usage", "--json"], 25)) {
        Some(out) => match parse_agy(&out, now) {
            Some(v) if !v.is_empty() => v,
            Some(_) => vec![Usage::empty(GEMINI, Status::NoData)],
            None => {
                // Sem login no agy (ou resposta de erro): pede para entrar uma vez.
                log::info!("uso do Antigravity: o agy não devolveu os limites (login?)");
                vec![Usage::empty(GEMINI, Status::Expired)]
            }
        },
        None => match previous {
            Some(mut p) if p.iter().any(|u| u.status == Status::Ok) => {
                p.retain(|u| u.status == Status::Ok);
                p
            }
            _ => vec![Usage::empty(GEMINI, Status::Offline)],
        },
    };
    *LAST.lock().unwrap() = Some((now, v.clone()));
    v
}

/// Roda um programa sem janela e devolve o que ele escreveu (None se falhar ou demorar demais).
/// Primeiro numa área de trabalho invisível (assim nem os filhos dele, como o atualizador do
/// agy, conseguem piscar um prompt na tela); se não der, do jeito simples, só sem janela.
fn run_hidden(exe: &Path, args: &[&str], max_secs: u64) -> Option<String> {
    match hidden_desktop::run(exe, args, home().unwrap_or_else(std::env::temp_dir).as_path(), max_secs) {
        Ok(out) => out,
        Err(()) => run_no_window(exe, args, home().unwrap_or_else(std::env::temp_dir).as_path(), max_secs),
    }
}

/// Pede um texto à IA que a pessoa já tem no PC (Claude Code; se não houver, Codex), sem abrir
/// janela nenhuma. Só roda quando a pessoa pede. `system` diz o que fazer; `text` é o texto dela.
/// Err = mensagem curta para mostrar.
pub fn ask(system: &str, text: &str, max_secs: u64) -> Result<String, String> {
    // Pasta vazia: a IA não lê projeto nenhum, só o texto mandado.
    let dir = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("VitralNT").join("ia");
    let _ = std::fs::create_dir_all(&dir);
    let run = |exe: &Path, args: &[&str]| match hidden_desktop::run(exe, args, &dir, max_secs) {
        Ok(out) => out,
        Err(()) => run_no_window(exe, args, &dir, max_secs),
    };
    if let Some(cli) = claude_cli() {
        let args = [
            "-p",
            "--model",
            "haiku",
            "--tools",
            "",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--system-prompt",
            system,
            text,
        ];
        return match run(&cli, &args) {
            Some(out) if !out.trim().is_empty() && !looks_like_error(&out) => Ok(out.trim().to_string()),
            Some(out) if !out.trim().is_empty() => Err(out.trim().lines().next().unwrap_or("").chars().take(160).collect()),
            _ => Err("O Claude não respondeu (confira se o login dele ainda vale)".into()),
        };
    }
    if let Some(cli) = codex_cli() {
        let answer = dir.join("resposta.txt");
        let _ = std::fs::remove_file(&answer);
        let prompt = format!("{system}\n\n---\n{text}");
        let out_arg = answer.to_string_lossy().into_owned();
        let args = ["exec", "--skip-git-repo-check", "--ephemeral", "-s", "read-only", "-o", &out_arg, &prompt];
        let _ = run(&cli, &args);
        let got = std::fs::read_to_string(&answer).unwrap_or_default();
        let _ = std::fs::remove_file(&answer);
        return if got.trim().is_empty() { Err("O Codex não respondeu".into()) } else { Ok(got.trim().to_string()) };
    }
    Err("Nenhuma IA encontrada no PC (instale o Claude Code ou o Codex)".into())
}

/// Respostas do Claude Code que são avisos, não o texto pedido.
fn looks_like_error(out: &str) -> bool {
    let first = out.trim_start().lines().next().unwrap_or("").to_ascii_lowercase();
    ["invalid api key", "please run /login", "not logged in", "credit balance is too low", "api error", "prompt is too long"].iter().any(|k| first.contains(k))
}

/// Roda programas numa área de trabalho própria e invisível ("VitralOculto"): toda janela que
/// eles ou os filhos deles abrirem fica lá, fora da tela do usuário. Sem administrador.
mod hidden_desktop {
    use std::io::Read;
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;
    use std::sync::OnceLock;
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, SetHandleInformation, WAIT_TIMEOUT};
    use windows::Win32::Security::SECURITY_ATTRIBUTES;
    use windows::Win32::System::Pipes::CreatePipe;
    use windows::Win32::System::StationsAndDesktops::{CreateDesktopW, DESKTOP_CONTROL_FLAGS};
    use windows::Win32::System::Threading::{CreateProcessW, TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTF_USESTDHANDLES, STARTUPINFOW};

    const NAME: &str = "VitralNTOculto";

    /// Cria a área uma vez e a mantém aberta enquanto o Vitral rodar.
    fn ready() -> bool {
        static DESK: OnceLock<bool> = OnceLock::new();
        *DESK.get_or_init(|| {
            // GENERIC_ALL: criar janelas, ler e escrever nela.
            match unsafe { CreateDesktopW(&HSTRING::from(NAME), PCWSTR::null(), None, DESKTOP_CONTROL_FLAGS(0), 0x1000_0000, None) } {
                Ok(_) => true,
                Err(e) => {
                    log::info!("área de trabalho invisível indisponível ({e}); programas rodam só sem janela");
                    false
                }
            }
        })
    }

    /// Aspas do jeito que os programas do Windows leem (barras antes de aspas contam).
    pub(super) fn quote(a: &str) -> String {
        if !a.is_empty() && !a.contains([' ', '\t', '"', '\n', '\r']) {
            return a.to_string();
        }
        let mut s = String::from("\"");
        let mut slashes = 0usize;
        for c in a.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    s.push_str(&"\\".repeat(slashes * 2 + 1));
                    s.push('"');
                    slashes = 0;
                }
                _ => {
                    s.push_str(&"\\".repeat(slashes));
                    slashes = 0;
                    s.push(c);
                }
            }
        }
        s.push_str(&"\\".repeat(slashes * 2));
        s.push('"');
        s
    }

    /// Err(()) = não deu para usar a área invisível (quem chamou tenta do jeito simples).
    pub fn run(exe: &Path, args: &[&str], cwd: &Path, max_secs: u64) -> Result<Option<String>, ()> {
        if !ready() {
            return Err(());
        }
        unsafe {
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
            let (mut rd, mut wr) = (HANDLE::default(), HANDLE::default());
            CreatePipe(&mut rd, &mut wr, Some(&sa), 0).map_err(|_| ())?;
            let _ = SetHandleInformation(rd, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            let mut desk: Vec<u16> = NAME.encode_utf16().chain(Some(0)).collect();
            let si = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                lpDesktop: PWSTR(desk.as_mut_ptr()),
                dwFlags: STARTF_USESTDHANDLES | STARTF_USESHOWWINDOW,
                wShowWindow: 0, // SW_HIDE
                hStdOutput: wr,
                ..Default::default()
            };
            let mut line: Vec<u16> = std::iter::once(quote(&exe.to_string_lossy()))
                .chain(args.iter().map(|a| quote(a)))
                .collect::<Vec<_>>()
                .join(" ")
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let mut pi = PROCESS_INFORMATION::default();
            let ok = CreateProcessW(&HSTRING::from(exe.as_os_str()), Some(PWSTR(line.as_mut_ptr())), None, None, true, CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT, None, &HSTRING::from(cwd.as_os_str()), &si, &mut pi);
            let _ = CloseHandle(wr);
            if ok.is_err() {
                let _ = CloseHandle(rd);
                return Err(());
            }
            let _ = CloseHandle(pi.hThread);
            let mut file = std::fs::File::from_raw_handle(rd.0 as _);
            // Lê aos pedaços num buffer compartilhado: o que chegou até o programa terminar vale.
            let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
            let sink = buf.clone();
            let reader = std::thread::Builder::new()
                .stack_size(64 * 1024)
                .spawn(move || {
                    let mut chunk = [0u8; 4096];
                    while let Ok(n) = file.read(&mut chunk) {
                        let mut b = sink.lock().unwrap();
                        if n == 0 || b.len() > 1024 * 1024 {
                            break;
                        }
                        b.extend_from_slice(&chunk[..n]);
                    }
                })
                .ok();
            let done = WaitForSingleObject(pi.hProcess, (max_secs * 1000) as u32) != WAIT_TIMEOUT;
            if !done {
                let _ = TerminateProcess(pi.hProcess, 1);
                log::info!("uso de IA: o programa demorou demais");
            }
            let _ = CloseHandle(pi.hProcess);
            // O atualizador do agy pode herdar a saída e segurar o cano aberto: espera no máximo 1 s
            // e fica com o que já chegou (a leitura termina sozinha quando ele fechar).
            let Some(r) = reader else { return Ok(None) };
            let t = std::time::Instant::now();
            while !r.is_finished() && t.elapsed().as_millis() < 1000 {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            let out = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
            Ok(done.then_some(out))
        }
    }
}

/// Do jeito simples: só sem janela (os filhos do programa ainda podem abrir a deles).
fn run_no_window(exe: &Path, args: &[&str], cwd: &Path, max_secs: u64) -> Option<String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new(exe)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || {
            let mut s = String::new();
            let _ = out.by_ref().take(1024 * 1024).read_to_string(&mut s);
            s
        })
        .ok()?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed().as_secs() < max_secs => std::thread::sleep(std::time::Duration::from_millis(200)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                log::info!("uso do Antigravity: o agy demorou demais");
                return None;
            }
        }
    }
    reader.join().ok()
}

/// Lê a resposta de `agy usage --json`: `command.data.groups[].buckets[]` com `window`,
/// `remaining_fraction` e `reset_time`. None se não for uma resposta de sucesso.
pub fn parse_agy(out: &str, now: i64) -> Option<Vec<Usage>> {
    // Pode haver texto antes do JSON (avisos de atualização): começa na primeira chave.
    let v = json::parse(&out[out.find('{')?..])?;
    if v.get("status").and_then(|s| s.str()).is_some_and(|s| !s.eq_ignore_ascii_case("SUCCESS")) {
        return None;
    }
    let groups = v.get("command")?.get("data")?.get("groups")?;
    let mut gem = Usage { sampled_at: now, ..Usage::empty(GEMINI, Status::Ok) };
    let mut others = Usage { sampled_at: now, ..Usage::empty(AG_OTHERS, Status::Ok) };
    for g in groups.arr() {
        let name = g.get("name").and_then(|n| n.str()).unwrap_or("").to_lowercase();
        let target = if name.contains("gemini") { &mut gem } else { &mut others };
        for b in g.get("buckets").map(|b| b.arr()).unwrap_or(&[]) {
            let Some(left) = b.get("remaining_fraction").and_then(|f| f.num()) else { continue };
            let window = format!("{} {}", b.get("window").and_then(|w| w.str()).unwrap_or(""), b.get("id").and_then(|w| w.str()).unwrap_or("")).to_lowercase();
            let week = window.contains("week");
            let minutes: u32 = if week { 10080 } else { 300 };
            // Sem hora de renovar: limite ainda não usado (0%). Se já houver gasto, conta a janela
            // inteira a partir de agora, para não mostrar 0% por engano.
            let resets_at = b.get("reset_time").and_then(|t| t.str()).and_then(parse_iso).unwrap_or(if left >= 1.0 { 0 } else { now + minutes as i64 * 60 });
            let w = Window { used: ((1.0 - left.clamp(0.0, 1.0)) * 100.0) as f32, resets_at, minutes };
            let slot = if week { &mut target.week } else { &mut target.session };
            // Mais de um modelo no mesmo grupo: vale o mais gasto.
            if slot.as_ref().is_none_or(|o| o.used < w.used) {
                *slot = Some(w);
            }
        }
    }
    Some([gem, others].into_iter().filter(|u| u.session.is_some() || u.week.is_some()).collect())
}

/// Login do Claude vencido: pede ao próprio Claude Code (`claude auth status`, escondido) que
/// confira o login, o que o faz renovar sozinho. O Vitral não toca no login; no máximo uma vez a
/// cada 30 min. O arquivo é relido 10 s depois (ver `claude`).
fn renew_claude_login(now: i64) {
    use std::sync::Mutex;
    static LAST_TRY: Mutex<i64> = Mutex::new(0);
    {
        let mut t = LAST_TRY.lock().unwrap();
        if now - *t < 30 * 60 {
            return;
        }
        *t = now;
    }
    let Some(cli) = claude_cli() else { return };
    let ok = run_hidden(&cli, &["auth", "status"], 40).is_some();
    log::info!("uso do Claude: login vencido; pedi ao Claude Code para renová-lo ({})", if ok { "respondeu" } else { "não respondeu" });
}

// ---------- ChatGPT ao vivo (Codex CLI) ----------

/// O Codex CLI oficial (`codex`), se estiver instalado. O `codex.exe` de dentro do app da loja
/// não pode ser aberto por outros programas.
pub fn codex_cli() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Programs").join("OpenAI").join("Codex").join("bin").join("codex.exe"))
        .filter(|p| p.is_file())
    {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join("codex.exe")).find(|p| p.is_file() && !p.to_string_lossy().contains("WindowsApps"))
}

fn chatgpt_live(online: bool) -> Option<Usage> {
    use std::sync::Mutex;
    static LAST: Mutex<Option<(i64, Option<Usage>)>> = Mutex::new(None);
    if !online {
        *LAST.lock().unwrap() = None;
        return None;
    }
    let now = now_unix();
    if let Some((t, u)) = LAST.lock().unwrap().as_ref() {
        if now - t < CLAUDE_EVERY {
            return u.clone();
        }
    }
    let previous = LAST.lock().unwrap().as_ref().and_then(|(_, u)| u.clone());
    let u = codex_cli().and_then(|exe| app_server_rate_limits(&exe)).and_then(|line| parse_codex_live(&line, now)).or(previous);
    *LAST.lock().unwrap() = Some((now, u.clone()));
    u
}

/// Conversa com `codex app-server` (uma linha JSON por mensagem): `initialize`, `initialized` e
/// `account/rateLimits/read`. Devolve a linha da resposta. No máximo 20 s.
fn app_server_rate_limits(exe: &Path) -> Option<String> {
    use std::io::{BufRead, Write};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = Command::new(exe)
        .arg("app-server")
        .current_dir(home().unwrap_or_else(std::env::temp_dir))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let _ = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut send = |s: &str| writeln!(stdin, "{s}").and_then(|_| stdin.flush()).is_ok();
    let mut answer = None;
    if send(r#"{"method":"initialize","id":0,"params":{"clientInfo":{"name":"vitral","title":"VitralNT","version":"0.1.0"}}}"#) {
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            let Ok(line) = rx.recv_timeout(left) else { break };
            let Some(v) = json::parse(&line) else { continue };
            match v.get("id").and_then(|i| i.num()) {
                Some(0.0) => {
                    if v.get("error").is_some() || !send(r#"{"method":"initialized","params":{}}"#) || !send(r#"{"method":"account/rateLimits/read","id":1}"#) {
                        break;
                    }
                }
                Some(1.0) => {
                    answer = Some(line);
                    break;
                }
                _ => {}
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    if answer.is_none() {
        log::info!("uso do ChatGPT: o Codex CLI não devolveu os limites (login?)");
    }
    answer
}

/// Resposta de `account/rateLimits/read`: `result.rateLimits.primary/secondary` com `usedPercent`,
/// `windowDurationMins` e `resetsAt`. A janela de 1 dia ou mais é a da semana.
pub fn parse_codex_live(line: &str, now: i64) -> Option<Usage> {
    let v = json::parse(line)?;
    let result = v.get("result")?;
    let win = |w: Option<&Value>| -> Option<Window> {
        let w = w?;
        Some(Window {
            used: w.get("usedPercent")?.num()? as f32,
            resets_at: w.get("resetsAt").and_then(|r| r.num()).map_or(0, |r| r as i64),
            minutes: w.get("windowDurationMins").and_then(|m| m.num()).map_or(300, |m| m as u32),
        })
    };
    let mut candidates = vec![result.get("rateLimits")];
    if let Some(Value::Obj(by)) = result.get("rateLimitsByLimitId") {
        candidates.extend(by.iter().map(|(_, v)| Some(v)));
    }
    for rl in candidates.into_iter().flatten() {
        let ws: Vec<Window> = [win(rl.get("primary")), win(rl.get("secondary"))].into_iter().flatten().collect();
        if ws.is_empty() {
            continue;
        }
        let mut u = Usage { sampled_at: now, ..Usage::empty("ChatGPT", Status::Ok) };
        for w in ws {
            if w.minutes >= 1440 {
                u.week = Some(w);
            } else {
                u.session = Some(w);
            }
        }
        u.plan = rl.get("planType").or_else(|| result.get("planType")).and_then(|p| p.str()).map(capitalize);
        return Some(u);
    }
    None
}

/// O Claude Code de terminal (`claude`), se estiver instalado.
pub fn claude_cli() -> Option<PathBuf> {
    if let Some(p) = home().map(|h| h.join(".local").join("bin").join("claude.exe")).filter(|p| p.is_file()) {
        return Some(p);
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).flat_map(|d| [d.join("claude.exe"), d.join("claude.cmd")]).find(|p| p.is_file())
}

/// Pasta do usuário (onde o Claude Code é aberto para renovar o login).
pub fn home_dir() -> Option<PathBuf> {
    home()
}

fn capitalize(p: &str) -> String {
    let mut c = p.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Resposta do servidor: `five_hour` e `seven_day`, cada um com `utilization` (0–100) e `resets_at`.
pub fn parse_claude(body: &str) -> Option<(Option<Window>, Option<Window>)> {
    let v = json::parse(body)?;
    let win = |k: &str, minutes: u32| -> Option<Window> {
        let w = v.get(k)?;
        Some(Window { used: w.get("utilization")?.num()? as f32, resets_at: w.get("resets_at").and_then(|r| r.str()).and_then(parse_iso).unwrap_or(0), minutes })
    };
    let (a, b) = (win("five_hour", 300), win("seven_day", 10080));
    (a.is_some() || b.is_some()).then_some((a, b))
}

/// "2026-12-10T22:00:00.123+00:00" ou "...Z" → segundos desde 1970 (UTC).
pub fn parse_iso(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    let num = |a: usize, n: usize| -> Option<i64> { s.get(a..a + n)?.parse().ok() };
    if b.len() < 19 {
        return None;
    }
    let days = crate::time::days_from_civil(num(0, 4)? as i32, num(5, 2)? as u32, num(8, 2)? as u32);
    let mut t = days * 86400 + num(11, 2)? * 3600 + num(14, 2)? * 60 + num(17, 2)?;
    // Fuso: depois dos segundos (pulando frações), "Z" ou "+hh:mm"/"-hh:mm".
    let mut i = 19;
    while i < b.len() && (b[i] == b'.' || b[i].is_ascii_digit()) {
        i += 1;
    }
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        let off = num(i + 1, 2)? * 3600 + num(i + 4, 2).unwrap_or(0) * 60;
        t -= if b[i] == b'+' { off } else { -off };
    }
    Some(t)
}

fn find_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Obj(items) => {
            for (k, x) in items {
                if k == key && matches!(x, Value::Obj(_)) {
                    return Some(x);
                }
                if let Some(f) = find_key(x, key) {
                    return Some(f);
                }
            }
            None
        }
        Value::Arr(a) => a.iter().find_map(|x| find_key(x, key)),
        _ => None,
    }
}

/// Os `n` arquivos .jsonl mais novos, olhando as pastas de data da mais recente para trás.
pub fn newest_files(dir: &Path, n: usize) -> Vec<PathBuf> {
    fn subdirs(d: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        v.sort();
        v.reverse();
        v
    }
    let mut out = Vec::new();
    for y in subdirs(dir) {
        for m in subdirs(&y) {
            for d in subdirs(&m) {
                let mut files: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
                    .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p)))
                    .collect();
                files.sort_by(|a, b| b.0.cmp(&a.0));
                out.extend(files.into_iter().map(|f| f.1));
                if out.len() >= n {
                    out.truncate(n);
                    return out;
                }
            }
        }
    }
    out
}

fn read_tail(p: &Path, max: u64) -> Option<String> {
    let mut f = std::fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let start = len.saturating_sub(max);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    f.read_to_end(&mut buf).ok()?;
    let s = String::from_utf8_lossy(&buf).into_owned();
    // Começou no meio de uma linha: descarta o pedaço.
    Some(if start > 0 { s.split_once('\n').map(|x| x.1.to_string()).unwrap_or_default() } else { s })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Roda o agy de verdade na área invisível (manual: cargo test -- --ignored agy_hidden).
    #[test]
    #[ignore]
    fn agy_hidden_desktop() {
        let exe = agy_cli().expect("agy instalado");
        let t = std::time::Instant::now();
        let out = hidden_desktop::run(&exe, &["usage", "--json"], std::env::temp_dir().as_path(), 25).expect("área invisível").expect("saída");
        let v = parse_agy(&out, now_unix()).expect("json do agy");
        println!("ok em {:?}: {} grupos", t.elapsed(), v.len());
    }

    #[test]
    fn codex_rate_limits() {
        let tail = r#"{"timestamp":"x","type":"event_msg","payload":{"type":"token_count","rate_limits":null}}
{"timestamp":"x","type":"event_msg","payload":{"type":"token_count","info":{},"rate_limits":{"limit_id":"codex","primary":{"used_percent":37.0,"window_minutes":300,"resets_at":1796876064},"secondary":{"used_percent":10.0,"window_minutes":10080,"resets_at":1796935205},"plan_type":"plus"}}}
{"timestamp":"x","type":"event_msg","payload":{"type":"token_count","rate_limits":null}}"#;
        let u = parse_codex_tail(tail).unwrap();
        assert_eq!(u.plan.as_deref(), Some("Plus"));
        let s = u.session.unwrap();
        assert_eq!((s.used, s.minutes, s.resets_at), (37.0, 300, 1796876064));
        assert_eq!(u.week.unwrap().used, 10.0);
        assert_eq!(s.used_now(1796876064), 0.0);
    }

    #[test]
    fn claude_usage() {
        let b = r#"{"five_hour":{"utilization":18.0,"resets_at":"2026-12-11T01:00:00.123456+00:00"},"seven_day":{"utilization":94,"resets_at":"2026-12-14T22:00:00Z"},"seven_day_opus":null}"#;
        let (s, w) = parse_claude(b).unwrap();
        let s = s.unwrap();
        assert_eq!(s.used, 18.0);
        assert_eq!(s.resets_at, parse_iso("2026-12-11T01:00:00Z").unwrap());
        assert_eq!(w.unwrap().used, 94.0);
        assert_eq!(parse_iso("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_iso("1970-01-01T00:00:00-03:00"), Some(3 * 3600));
    }

    #[test]
    fn groups_join_session_and_week() {
        let now = 1_000_000;
        let w = |used: f32, secs: i64, minutes: u32| Some(Window { used, resets_at: now + secs, minutes });
        let v = vec![
            Usage { provider: "ChatGPT", plan: None, session: w(5.0, 3000, 300), week: w(16.0, 86_400 * 6, 10080), sampled_at: now, status: Status::Ok },
            Usage { provider: "Claude", plan: None, session: w(90.0, 9000, 300), week: w(40.0, 86_400 * 2, 10080), sampled_at: now, status: Status::Ok },
        ];
        let g = groups(&v, now);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].key, "claude");
        assert_eq!(g[0].metrics.iter().map(|m| m.tag).collect::<Vec<_>>(), ["5h", "sem"]);
        assert_eq!(g[1].metrics.len(), 2);
        assert_eq!(group_key("codex.semana"), "codex");
        assert_eq!(group_key("codex"), "codex");
    }

    #[test]
    fn claude_cache() {
        let u = Usage { provider: "Claude", plan: Some("Pro".into()), session: None, week: Some(Window { used: 55.0, resets_at: 2000, minutes: 10080 }), sampled_at: 1000, status: Status::Ok };
        let text = format!("{}\n{}\n-\n55 2000 10080\n", u.sampled_at, "Pro");
        let r = parse_claude_cache(&text, 1500).unwrap();
        assert_eq!(r.plan.as_deref(), Some("Pro"));
        assert!(r.session.is_none());
        assert_eq!(r.week.unwrap().resets_at, 2000);
        assert!(parse_claude_cache(&text, 1000 + 90_000).is_none());
        assert!(parse_claude_cache("lixo", 1500).is_none());
    }

    #[test]
    fn antigravity_usage() {
        let out = r#"Atualização disponível
{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[
 {"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.92,"reset_time":"2026-12-05T11:36:33Z"},
   {"id":"gemini-5h","window":"five_hour","remaining_fraction":0.5,"reset_time":"2026-12-01T10:00:00Z"}]},
 {"name":"Claude and GPT Models","buckets":[{"id":"other-weekly","window":"weekly","remaining_fraction":1.0,"reset_time":"2026-12-05T11:36:33Z"}]}]}}}"#;
        let v = parse_agy(out, 5).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].provider, GEMINI);
        assert!((v[0].week.as_ref().unwrap().used - 8.0).abs() < 0.01);
        assert!((v[0].session.as_ref().unwrap().used - 50.0).abs() < 0.01);
        assert_eq!(v[1].provider, AG_OTHERS);
        assert!(v[1].session.is_none());
        assert_eq!(short_name(AG_OTHERS), "Antigravity");
        // Gemini e Claude/GPT do Antigravity num cartão só, na ordem certa e com chaves diferentes.
        let g = groups(&v, 5);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].key, "antigravity");
        let labels: Vec<_> = g[0].metrics.iter().map(|m| m.label).collect();
        assert_eq!(labels, ["Modelos Gemini (5 h)", "Modelos Gemini (semana)", "Outros modelos (semana)"]);
        let mut keys: Vec<_> = g[0].metrics.iter().map(|m| m.key.clone()).collect();
        keys.dedup();
        assert_eq!(keys.len(), 3);
        assert!(parse_agy(r#"{"status":"ERROR"}"#, 5).is_none());
        let used = r#"{"status":"SUCCESS","command":{"data":{"groups":[{"name":"Claude and GPT models","buckets":[{"id":"3p-5h","window":"5h","remaining_fraction":0.6,"reset_time":""}]}]}}}"#;
        let v = parse_agy(used, 100).unwrap();
        let s = v[0].session.as_ref().unwrap();
        assert_eq!(s.resets_at, 100 + 300 * 60);
        assert!((s.used - 40.0).abs() < 0.01);
    }

    #[test]
    fn chatgpt_live() {
        let line = r#"{"id":1,"result":{"rateLimits":{"limitId":"codex","limitName":null,"primary":{"usedPercent":25,"windowDurationMins":300,"resetsAt":1730947200},"secondary":{"usedPercent":40,"windowDurationMins":10080,"resetsAt":1731500000},"rateLimitReachedType":null},"rateLimitsByLimitId":{}}}"#;
        let u = parse_codex_live(line, 7).unwrap();
        assert_eq!(u.provider, "ChatGPT");
        assert_eq!(u.session.as_ref().unwrap().used, 25.0);
        assert_eq!(u.week.as_ref().unwrap().resets_at, 1731500000);
        let only_other = r#"{"id":1,"result":{"rateLimits":{"limitId":"premium","primary":null,"secondary":null},"rateLimitsByLimitId":{"codex":{"primary":{"usedPercent":10,"windowDurationMins":300,"resetsAt":5}}}}}"#;
        assert_eq!(parse_codex_live(only_other, 7).unwrap().session.unwrap().used, 10.0);
        assert!(parse_codex_live(r#"{"id":1,"error":{"code":-32603}}"#, 7).is_none());
    }

    #[test]
    fn no_limits() {
        assert!(parse_codex_tail(r#"{"rate_limits":null}"#).is_none());
    }

    #[test]
    fn pace_and_order() {
        let now = 1_000_000;
        // Sessão de 5 h na metade do tempo e 80% usado: acaba antes de renovar.
        let a = Usage { provider: "Claude", plan: None, session: Some(Window { used: 80.0, resets_at: now + 9000, minutes: 300 }), week: Some(Window { used: 10.0, resets_at: now + 86_400 * 5, minutes: 10080 }), sampled_at: now, status: Status::Ok };
        let m = metrics(&[a], now);
        assert_eq!(m[0].key, "claude.sessao");
        let p = m[0].pace(now).unwrap();
        assert!(p.at_reset > 150.0 && p.runs_out_at.unwrap() < now + 9000);
        assert!(m[1].pace(now).unwrap().runs_out_at.is_none());
        assert!(to_json(&[], now).starts_with("{\"limits\":["));
    }
}

#[cfg(test)]
mod quote_tests {
    use super::hidden_desktop::quote;

    #[test]
    fn windows_quoting() {
        assert_eq!(quote("abc"), "abc");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote(r#"diz "oi""#), r#""diz \"oi\"""#);
        assert_eq!(quote(r"C:\pasta \"), r#""C:\pasta \\""#);
    }
}

#[cfg(test)]
mod ask_live {
    /// Teste manual: pede à IA do PC para corrigir uma frase curta.
    #[test]
    #[ignore]
    fn fix_a_sentence() {
        let t = std::time::Instant::now();
        let r = super::ask("Corrija a ortografia e a gramática do texto. Responda só com o texto corrigido.", "eu fui no mercado ontem e comprei \"pão\" e leiti", 60);
        println!("{:.1} s => {r:?}", t.elapsed().as_secs_f32());
        assert!(r.is_ok());
    }
}
