//! Tarefas, notas e lembretes, guardados em %APPDATA%\Vitral\produtividade.txt (com cópia .bak).

use std::path::PathBuf;

use crate::time::*;

/// Colunas do quadro de tarefas.
pub const COLUNAS: [&str; 3] = ["A fazer", "Fazendo", "Feito"];

#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub id: u64,
    pub text: String,
    pub col: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: u64,
    pub text: String,
}

/// Com que frequência o lembrete volta.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repeat {
    #[default]
    Never,
    Daily,
    /// Segunda a sexta.
    Weekdays,
    Weekly,
}

impl Repeat {
    pub const ALL: [Repeat; 4] = [Repeat::Never, Repeat::Daily, Repeat::Weekdays, Repeat::Weekly];

    fn code(self) -> &'static str {
        match self {
            Repeat::Never => "",
            Repeat::Daily => "d",
            Repeat::Weekdays => "u",
            Repeat::Weekly => "s",
        }
    }

    fn from_code(c: &str) -> Self {
        match c {
            "d" => Repeat::Daily,
            "u" => Repeat::Weekdays,
            "s" => Repeat::Weekly,
            _ => Repeat::Never,
        }
    }

    /// Nome para mostrar (em português; a tela traduz).
    pub fn label(self) -> &'static str {
        match self {
            Repeat::Never => "Não repete",
            Repeat::Daily => "Todo dia",
            Repeat::Weekdays => "Dias úteis",
            Repeat::Weekly => "Toda semana",
        }
    }

    /// A próxima opção (para o botão que alterna).
    pub fn cycle(self) -> Self {
        let i = Self::ALL.iter().position(|r| *r == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    /// Próxima vez depois de `now` (minutos locais), mantendo a hora do dia de `at`.
    pub fn next_after(self, at: i64, now: i64) -> i64 {
        let step = match self {
            Repeat::Never => return at,
            Repeat::Daily | Repeat::Weekdays => 1440,
            Repeat::Weekly => 7 * 1440,
        };
        let mut t = at;
        if t <= now {
            t += ((now - t) / step + 1) * step;
        }
        if self == Repeat::Weekdays {
            while !is_weekday(t.div_euclid(1440)) {
                t += 1440;
            }
        }
        t
    }
}

/// Dias desde 1970 caem de segunda a sexta? (1/1/1970 foi quinta-feira.)
pub fn is_weekday(day: i64) -> bool {
    let wd = (day + 4).rem_euclid(7); // 0 = domingo
    (1..=5).contains(&wd)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reminder {
    pub id: u64,
    pub text: String,
    /// Minutos locais desde 1970.
    pub at: i64,
    pub done: bool,
    pub repeat: Repeat,
}

#[derive(Default)]
pub struct Store {
    pub tasks: Vec<Task>,
    pub notes: Vec<Note>,
    pub reminders: Vec<Reminder>,
    next_id: u64,
    path: Option<PathBuf>,
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\r', "").replace('\n', "\\n")
}

fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl Store {
    pub fn load(path: PathBuf) -> Self {
        // O arquivo certo tem sempre a linha do começo: vazio ou estragado, vale a cópia.
        let text = vitral_core::safefile::read_text(&path)
            .or_else(|| vitral_core::safefile::read_text(&path.with_extension("bak")))
            .unwrap_or_default();
        let mut s = Self::parse(&text);
        s.path = Some(path);
        s
    }

    pub fn parse(text: &str) -> Self {
        let mut s = Self::default();
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            let id = f.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
            match f.first().copied() {
                Some("T") if f.len() >= 4 => s.tasks.push(Task { id, col: f[2].parse().unwrap_or(0).min(2), text: unesc(f[3]) }),
                Some("N") if f.len() >= 3 => s.notes.push(Note { id, text: unesc(f[2]) }),
                Some("R") if f.len() >= 5 => {
                    if let Ok(at) = f[2].parse() {
                        let repeat = Repeat::from_code(f.get(5).copied().unwrap_or(""));
                        s.reminders.push(Reminder { id, at, done: f[3] == "1", text: unesc(f[4]), repeat });
                    }
                }
                _ => {}
            }
            s.next_id = s.next_id.max(id + 1);
        }
        s.next_id = s.next_id.max(1);
        s
    }

    pub fn serialize(&self) -> String {
        let mut out = String::from("# VitralNT: tarefas (T), notas (N) e lembretes (R)\n");
        for t in &self.tasks {
            out.push_str(&format!("T\t{}\t{}\t{}\n", t.id, t.col, esc(&t.text)));
        }
        for n in &self.notes {
            out.push_str(&format!("N\t{}\t{}\n", n.id, esc(&n.text)));
        }
        for r in &self.reminders {
            out.push_str(&format!("R\t{}\t{}\t{}\t{}\t{}\n", r.id, r.at, r.done as u8, esc(&r.text), r.repeat.code()));
        }
        out
    }

    /// Grava (o arquivo anterior vira .bak).
    pub fn save(&self) {
        let Some(p) = &self.path else { return };
        if vitral_core::safefile::read_text(p).is_some() {
            let _ = std::fs::copy(p, p.with_extension("bak"));
        }
        if let Err(e) = vitral_core::safefile::write(p, self.serialize()) {
            log::warn!("produtividade: não consegui gravar {} ({e})", p.display());
        }
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id - 1
    }

    pub fn add_task(&mut self, text: &str) {
        let id = self.id();
        self.tasks.push(Task { id, text: text.trim().to_string(), col: 0 });
    }

    pub fn add_note(&mut self, text: &str) -> u64 {
        let id = self.id();
        self.notes.insert(0, Note { id, text: text.to_string() });
        id
    }

    pub fn add_reminder(&mut self, text: &str, at: i64) {
        self.add_repeating(text, at, Repeat::Never);
    }

    pub fn add_repeating(&mut self, text: &str, at: i64, repeat: Repeat) {
        let id = self.id();
        let at = if repeat == Repeat::Weekdays { repeat.next_after(at, at - 1) } else { at };
        self.reminders.push(Reminder { id, text: text.trim().to_string(), at, done: false, repeat });
        self.reminders.sort_by_key(|r| (r.done, r.at));
    }

    /// Troca a repetição de um lembrete (um já avisado volta a valer, na próxima vez).
    pub fn set_repeat(&mut self, id: u64, repeat: Repeat, now: i64) {
        if let Some(r) = self.reminders.iter_mut().find(|r| r.id == id) {
            r.repeat = repeat;
            if repeat != Repeat::Never && (r.done || r.at <= now) {
                r.at = repeat.next_after(r.at, now);
                r.done = false;
            } else if repeat == Repeat::Weekdays {
                r.at = repeat.next_after(r.at, r.at - 1);
            }
        }
        self.reminders.sort_by_key(|r| (r.done, r.at));
    }

    /// Avisa de novo daqui a `minutes` (um lembrete avulso com o mesmo texto).
    pub fn snooze(&mut self, text: &str, now: i64, minutes: i64) {
        self.add_reminder(text, now + minutes);
    }

    /// Lembretes vencidos ainda não avisados. Os avulsos ficam marcados como avisados;
    /// os que repetem passam para a próxima vez.
    pub fn due(&mut self, now: i64) -> Vec<Reminder> {
        let mut out = Vec::new();
        for r in &mut self.reminders {
            if !r.done && r.at <= now {
                out.push(r.clone());
                if r.repeat == Repeat::Never {
                    r.done = true;
                } else {
                    r.at = r.repeat.next_after(r.at, now);
                }
            }
        }
        if !out.is_empty() {
            self.reminders.sort_by_key(|r| (r.done, r.at));
        }
        out
    }

    /// Próximo lembrete pendente (minutos locais).
    pub fn next_due(&self) -> Option<i64> {
        self.reminders.iter().filter(|r| !r.done).map(|r| r.at).min()
    }
}

/// Tira do texto um pedido de repetição ("todo dia", "dias úteis", "toda semana", também em inglês e espanhol).
pub fn parse_repeat(input: &str) -> (String, Repeat) {
    const PHRASES: [(&str, Repeat); 22] = [
        ("de segunda a sexta", Repeat::Weekdays),
        ("every weekday", Repeat::Weekdays),
        ("dias úteis", Repeat::Weekdays),
        ("dias uteis", Repeat::Weekdays),
        ("días hábiles", Repeat::Weekdays),
        ("weekdays", Repeat::Weekdays),
        ("todos os dias", Repeat::Daily),
        ("todos los días", Repeat::Daily),
        ("todos los dias", Repeat::Daily),
        ("todo dia", Repeat::Daily),
        ("todo día", Repeat::Daily),
        ("diariamente", Repeat::Daily),
        ("every day", Repeat::Daily),
        ("daily", Repeat::Daily),
        ("todas as semanas", Repeat::Weekly),
        ("toda semana", Repeat::Weekly),
        ("cada semana", Repeat::Weekly),
        ("todas las semanas", Repeat::Weekly),
        ("semanalmente", Repeat::Weekly),
        ("every week", Repeat::Weekly),
        ("weekly", Repeat::Weekly),
        ("toda a semana", Repeat::Weekly),
    ];
    let low = input.to_lowercase();
    for (p, r) in PHRASES {
        // Só palavras inteiras.
        let mut from = 0;
        while let Some(i) = low[from..].find(p).map(|i| i + from) {
            let end = i + p.len();
            let before_ok = low[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric());
            let after_ok = low[end..].chars().next().is_none_or(|c| !c.is_alphanumeric());
            if before_ok && after_ok && input.is_char_boundary(i) && input.is_char_boundary(end) && low.len() == input.len() {
                let rest = format!("{} {}", &input[..i], &input[end..]);
                return (rest.split_whitespace().collect::<Vec<_>>().join(" "), r);
            }
            from = end;
        }
    }
    (input.to_string(), Repeat::Never)
}

/// Lê quando avisar no fim do texto: "Ligar pro João 15:30", "Pagar conta amanhã 9h",
/// "Tirar a pizza em 20 min", "Dentista 12/01 14:00". Devolve (texto sem o horário, quando).
pub fn parse_when(input: &str, now: i64) -> Option<(String, i64)> {
    let words: Vec<&str> = input.split_whitespace().collect();
    let low: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let n = low.len();
    let text = |k: usize| {
        let mut t = words[..k].join(" ");
        for tail in [" às", " as", " em", " hoje", " amanhã", " amanha", " dia"] {
            while t.to_lowercase().ends_with(tail) {
                t.truncate(t.len() - tail.len());
            }
        }
        t.trim_end_matches([',', ' ', '-']).to_string()
    };
    // "em 20 min", "20min", "em 2 h", "em 1 hora".
    for k in (0..n).rev().take(3) {
        let joined = low[k..].join("");
        let em = joined.starts_with("em") || (k > 0 && low[k - 1] == "em");
        let joined = joined.strip_prefix("em").unwrap_or(&joined);
        let digits: String = joined.chars().take_while(|c| c.is_ascii_digit()).collect();
        let unit = &joined[digits.len()..];
        if let Ok(v) = digits.parse::<i64>() {
            let mins = match unit {
                "m" | "min" | "mins" | "minuto" | "minutos" => Some(v),
                "hora" | "horas" => Some(v * 60),
                // "9h" sozinho é horário; "em 2h" é daqui a duas horas.
                "h" if em => Some(v * 60),
                _ => None,
            };
            if let Some(m) = mins {
                let k0 = if k > 0 && low[k - 1] == "em" { k - 1 } else { k };
                let start = if low[k] == "em" || k0 < k { k0 } else { k };
                return Some((text(start), now + m));
            }
        }
    }
    // Hora no fim: "15:30", "15h", "15h30", "9h".
    let hm = |w: &str| -> Option<(u32, u32)> {
        let (h, m) = if let Some((h, m)) = w.split_once(':') {
            (h, m)
        } else if let Some((h, m)) = w.split_once('h') {
            (h, if m.is_empty() { "0" } else { m })
        } else {
            return None;
        };
        let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
        (h < 24 && m < 60).then_some((h, m))
    };
    let last = n.checked_sub(1)?;
    let (h, m) = hm(&low[last])?;
    let today = now.div_euclid(1440);
    let mut k = last;
    // Antes da hora: "amanhã", "hoje" ou "12/01".
    let mut day = None;
    let mut j = last;
    while j > 0 && matches!(low[j - 1].as_str(), "às" | "as" | "a's") {
        j -= 1;
    }
    if j > 0 {
        let w = low[j - 1].as_str();
        if w == "amanhã" || w == "amanha" {
            day = Some(today + 1);
            k = j - 1;
        } else if w == "hoje" {
            day = Some(today);
            k = j - 1;
        } else if let Some((d, mo)) = w.split_once('/') {
            if let (Ok(d), Ok(mo)) = (d.parse::<u32>(), mo.parse::<u32>()) {
                if (1..=12).contains(&mo) && d >= 1 && d <= 31 {
                    let (y, cm, cd) = civil_from_days(today);
                    let mut y2 = y;
                    if (mo, d) < (cm, cd) {
                        y2 += 1;
                    }
                    day = Some(days_from_civil(y2, mo, d));
                    k = j - 1;
                }
            }
        }
    }
    if day.is_none() {
        k = j;
    }
    let mut at = day.unwrap_or(today) * 1440 + h as i64 * 60 + m as i64;
    if day.is_none() && at <= now {
        at += 1440; // já passou hoje: amanhã
    }
    Some((text(k), at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut s = Store::default();
        s.add_task("Comprar\tpão\nleite");
        s.add_note("linha 1\nlinha 2 \\ fim");
        s.add_reminder("Ligar", 100);
        let t = Store::parse(&s.serialize());
        assert_eq!(t.tasks, s.tasks);
        assert_eq!(t.notes, s.notes);
        assert_eq!(t.reminders, s.reminders);
        assert!(t.next_id >= 3);
        // Arquivo antigo (sem a coluna da repetição) continua valendo.
        let old = Store::parse("R\t7\t100\t0\tLigar\n");
        assert_eq!(old.reminders[0].repeat, Repeat::Never);
        let mut r = Store::default();
        r.add_repeating("Remédio", 100, Repeat::Daily);
        assert_eq!(Store::parse(&r.serialize()).reminders, r.reminders);
    }

    #[test]
    fn repeating() {
        // Quarta, 9/12/2026, 08:00.
        let wed = to_min(2026, 12, 9, 8, 0);
        let mut s = Store::default();
        s.add_repeating("Remédio", wed, Repeat::Daily);
        assert_eq!(s.due(wed).len(), 1);
        assert!(!s.reminders[0].done);
        assert_eq!(s.reminders[0].at, wed + 1440);
        // Computador desligado por 3 dias: avisa uma vez e segue para a próxima.
        assert_eq!(s.due(wed + 3 * 1440 + 5).len(), 1);
        assert_eq!(s.reminders[0].at, wed + 4 * 1440);
        // Dias úteis: sexta 08:00 → segunda 08:00.
        let fri = to_min(2026, 12, 11, 8, 0);
        assert_eq!(Repeat::Weekdays.next_after(fri, fri), to_min(2026, 12, 14, 8, 0));
        // Criado para um sábado: começa na segunda.
        let mut w = Store::default();
        w.add_repeating("Ponto", to_min(2026, 12, 12, 9, 0), Repeat::Weekdays);
        assert_eq!(w.reminders[0].at, to_min(2026, 12, 14, 9, 0));
        assert_eq!(Repeat::Weekly.next_after(wed, wed), wed + 7 * 1440);
        // Adiar cria um avulso.
        s.snooze("Remédio", wed, 10);
        assert_eq!(s.reminders.iter().filter(|r| r.repeat == Repeat::Never).count(), 1);
        // Ligar a repetição num lembrete já avisado faz ele voltar.
        let mut d = Store::default();
        d.add_reminder("Água", wed);
        d.due(wed);
        d.set_repeat(d.reminders[0].id, Repeat::Daily, wed + 30);
        assert!(!d.reminders[0].done);
        assert_eq!(d.reminders[0].at, wed + 1440);
    }

    #[test]
    fn repeat_words() {
        assert_eq!(parse_repeat("Remédio todo dia 8h"), ("Remédio 8h".into(), Repeat::Daily));
        assert_eq!(parse_repeat("Bater ponto dias úteis 9:00"), ("Bater ponto 9:00".into(), Repeat::Weekdays));
        assert_eq!(parse_repeat("Lixo toda semana 20h"), ("Lixo 20h".into(), Repeat::Weekly));
        assert_eq!(parse_repeat("Water plants every day 7:30"), ("Water plants 7:30".into(), Repeat::Daily));
        assert_eq!(parse_repeat("Ligar pro João 15:30"), ("Ligar pro João 15:30".into(), Repeat::Never));
        // Não pega pedaço de palavra.
        assert_eq!(parse_repeat("Ver weeklyreport 9h").1, Repeat::Never);
    }

    #[test]
    fn when() {
        let now = to_min(2026, 12, 10, 13, 45);
        assert_eq!(parse_when("Ligar pro João 15:30", now), Some(("Ligar pro João".into(), to_min(2026, 12, 10, 15, 30))));
        assert_eq!(parse_when("Reunião às 9h", now), Some(("Reunião".into(), to_min(2026, 12, 11, 9, 0))));
        assert_eq!(parse_when("Pagar conta amanhã 9h30", now), Some(("Pagar conta".into(), to_min(2026, 12, 11, 9, 30))));
        assert_eq!(parse_when("Tirar a pizza em 20 min", now), Some(("Tirar a pizza".into(), now + 20)));
        assert_eq!(parse_when("Alongar 2h", now), Some(("Alongar".into(), to_min(2026, 12, 11, 2, 0))));
        assert_eq!(parse_when("Remédio em 2 horas", now), Some(("Remédio".into(), now + 120)));
        assert_eq!(parse_when("Dentista 12/01 14:00", now), Some(("Dentista".into(), to_min(2027, 1, 12, 14, 0))));
        assert_eq!(parse_when("Sem horário", now), None);
        let mut s = Store::default();
        s.add_reminder("a", now - 1);
        s.add_reminder("b", now + 10);
        assert_eq!(s.due(now).len(), 1);
        assert_eq!(s.next_due(), Some(now + 10));
    }
}
