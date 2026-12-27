//! Vitral Flow: automações "Quando → Se → Então", sem programação.
//!
//! Cada regra espera um aviso que o Windows (ou o próprio Vitral) já manda: jogo em tela
//! cheia, aparelho de som conectado, monitor novo, arquivo baixado, conversão pronta,
//! agente concluído, câmera/microfone em uso, bateria. O horário usa um único
//! temporizador marcado para o próximo minuto escolhido. Nada fica verificando à toa.
//!
//! As regras ficam em `flow.txt` na pasta do Vitral (com cópia `flow.txt.bak`).

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Quanto dura uma ação de liga/desliga quando o "Quando" é um momento (e não um estado).
pub const TOGGLE_FOR: Duration = Duration::from_secs(3600);
/// Ações por regra.
pub const MAX_ACTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// Um jogo em tela cheia (dura enquanto o jogo estiver na frente).
    Game,
    /// Um fone ou caixa de som foi conectado.
    Audio,
    /// Um monitor foi conectado.
    Monitor,
    /// Um horário do dia, em minutos desde a meia-noite.
    Time(u16),
    /// Uma imagem terminou de baixar na pasta Downloads.
    Image,
    /// Uma conversão terminou.
    Conversion,
    /// Um agente de IA concluiu a tarefa.
    Agent,
    /// Câmera ou microfone em uso (dura enquanto estiverem em uso).
    Meeting,
    /// Bateria abaixo de N% fora da tomada (dura até ligar o carregador).
    Battery(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cond {
    Always,
    OnBattery,
    OnPower,
    Weekdays,
    Weekend,
    Day,
    Night,
    Music,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Modo jogo do Vitral (prioridade baixa, sem atualizar a barra).
    GameMode,
    /// Silenciar as notificações mostradas pelo Vitral.
    Quiet,
    /// Trocar a saída de som para o aparelho que acabou de conectar.
    AudioOut,
    /// Voltar as janelas para onde estavam com estes monitores.
    Windows,
    /// Tema do Windows escuro ou claro.
    Dark,
    Light,
    /// Brilho da tela em %.
    Brightness(u8),
    /// Oferecer converter ou organizar a imagem baixada.
    OfferImage,
    /// Mostrar o resultado (arquivo) na ilha.
    ShowResult,
    /// Aviso na ilha com o texto da regra e um som.
    Notice,
    /// Modo privacidade: notificações sem conteúdo e sem histórico da área de transferência.
    Privacy,
    /// Economia: vidro fixo e papel de parede animado parado.
    Eco,
    /// Pausar a música.
    Pause,
}

impl Trigger {
    pub const CHOICES: [Trigger; 9] = [
        Trigger::Game,
        Trigger::Audio,
        Trigger::Monitor,
        Trigger::Time(19 * 60),
        Trigger::Image,
        Trigger::Conversion,
        Trigger::Agent,
        Trigger::Meeting,
        Trigger::Battery(20),
    ];

    /// Estados duram: as ações de liga/desliga voltam sozinhas quando o estado acaba.
    pub fn is_state(self) -> bool {
        matches!(self, Trigger::Game | Trigger::Meeting | Trigger::Battery(_))
    }

    pub fn same_kind(self, other: Trigger) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }

    /// Nome curto (traduzível) para a lista "Quando".
    pub fn label(self) -> &'static str {
        match self {
            Trigger::Game => "Abrir um jogo",
            Trigger::Audio => "Conectar um fone ou caixa de som",
            Trigger::Monitor => "Conectar um monitor",
            Trigger::Time(_) => "Chegar a um horário",
            Trigger::Image => "Baixar uma imagem",
            Trigger::Conversion => "Terminar uma conversão",
            Trigger::Agent => "Um agente de IA concluir",
            Trigger::Meeting => "Iniciar uma reunião",
            Trigger::Battery(_) => "Bateria ficar baixa",
        }
    }

    /// Texto com o detalhe ("Chegar às 19:00", "Bateria abaixo de 20%"), já traduzido.
    pub fn describe(self) -> String {
        use vitral_core::i18n::tr;
        match self {
            Trigger::Time(m) => format!("{} {}", tr("Às"), hhmm(m)),
            Trigger::Battery(p) => format!("{} {p}%", tr("Bateria abaixo de")),
            t => tr(t.label()).into_owned(),
        }
    }

    fn key(self) -> String {
        match self {
            Trigger::Game => "jogo".into(),
            Trigger::Audio => "fone".into(),
            Trigger::Monitor => "monitor".into(),
            Trigger::Time(m) => format!("hora:{m}"),
            Trigger::Image => "imagem".into(),
            Trigger::Conversion => "conversao".into(),
            Trigger::Agent => "agente".into(),
            Trigger::Meeting => "reuniao".into(),
            Trigger::Battery(p) => format!("bateria:{p}"),
        }
    }

    fn parse(s: &str) -> Option<Self> {
        let (k, v) = s.split_once(':').unwrap_or((s, ""));
        Some(match k {
            "jogo" => Trigger::Game,
            "fone" => Trigger::Audio,
            "monitor" => Trigger::Monitor,
            "hora" => Trigger::Time(v.parse::<u16>().ok().filter(|m| *m < 24 * 60)?),
            "imagem" => Trigger::Image,
            "conversao" => Trigger::Conversion,
            "agente" => Trigger::Agent,
            "reuniao" => Trigger::Meeting,
            "bateria" => Trigger::Battery(v.parse::<u8>().ok().filter(|p| (1..=99).contains(p))?),
            _ => return None,
        })
    }
}

impl Cond {
    pub const ALL: [Cond; 8] = [Cond::Always, Cond::OnBattery, Cond::OnPower, Cond::Weekdays, Cond::Weekend, Cond::Day, Cond::Night, Cond::Music];

    pub fn label(self) -> &'static str {
        match self {
            Cond::Always => "Sempre",
            Cond::OnBattery => "Só na bateria",
            Cond::OnPower => "Só na tomada",
            Cond::Weekdays => "Só em dias úteis",
            Cond::Weekend => "Só no fim de semana",
            Cond::Day => "Só de dia (7h às 19h)",
            Cond::Night => "Só à noite (19h às 7h)",
            Cond::Music => "Só com música tocando",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Cond::Always => "sempre",
            Cond::OnBattery => "bateria",
            Cond::OnPower => "tomada",
            Cond::Weekdays => "uteis",
            Cond::Weekend => "fimdesemana",
            Cond::Day => "dia",
            Cond::Night => "noite",
            Cond::Music => "musica",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Cond::ALL.into_iter().find(|c| c.key() == s)
    }

    pub fn holds(self, ctx: &Ctx) -> bool {
        let day = (7..19).contains(&ctx.hour);
        match self {
            Cond::Always => true,
            Cond::OnBattery => ctx.on_battery,
            Cond::OnPower => !ctx.on_battery,
            Cond::Weekdays => (1..=5).contains(&ctx.weekday),
            Cond::Weekend => !(1..=5).contains(&ctx.weekday),
            Cond::Day => day,
            Cond::Night => !day,
            Cond::Music => ctx.music,
        }
    }
}

impl Act {
    pub const CHOICES: [Act; 16] = [
        Act::GameMode,
        Act::Quiet,
        Act::AudioOut,
        Act::Windows,
        Act::Dark,
        Act::Light,
        Act::Brightness(30),
        Act::Brightness(50),
        Act::Brightness(70),
        Act::Brightness(100),
        Act::OfferImage,
        Act::ShowResult,
        Act::Notice,
        Act::Privacy,
        Act::Eco,
        Act::Pause,
    ];

    /// Liga/desliga que dura (volta sozinho).
    pub fn is_toggle(self) -> bool {
        matches!(self, Act::GameMode | Act::Quiet | Act::Privacy | Act::Eco)
    }

    pub fn label(self) -> &'static str {
        match self {
            Act::GameMode => "Ativar o modo jogo",
            Act::Quiet => "Silenciar notificações",
            Act::AudioOut => "Trocar a saída de áudio",
            Act::Windows => "Restaurar a organização das janelas",
            Act::Dark => "Tema escuro",
            Act::Light => "Tema claro",
            Act::Brightness(_) => "Brilho",
            Act::OfferImage => "Oferecer conversão e organização",
            Act::ShowResult => "Mostrar o resultado na ilha",
            Act::Notice => "Emitir um aviso personalizado",
            Act::Privacy => "Ativar o modo privacidade",
            Act::Eco => "Ativar a economia de recursos",
            Act::Pause => "Pausar a música",
        }
    }

    pub fn describe(self) -> String {
        use vitral_core::i18n::tr;
        match self {
            Act::Brightness(p) => format!("{} {p}%", tr("Brilho")),
            a => tr(a.label()).into_owned(),
        }
    }

    fn key(self) -> String {
        match self {
            Act::GameMode => "modo_jogo".into(),
            Act::Quiet => "silenciar".into(),
            Act::AudioOut => "saida_audio".into(),
            Act::Windows => "janelas".into(),
            Act::Dark => "tema_escuro".into(),
            Act::Light => "tema_claro".into(),
            Act::Brightness(p) => format!("brilho:{p}"),
            Act::OfferImage => "oferecer_imagem".into(),
            Act::ShowResult => "mostrar_resultado".into(),
            Act::Notice => "aviso".into(),
            Act::Privacy => "privacidade".into(),
            Act::Eco => "economia".into(),
            Act::Pause => "pausar_musica".into(),
        }
    }

    fn parse(s: &str) -> Option<Self> {
        let (k, v) = s.split_once(':').unwrap_or((s, ""));
        Some(match k {
            "modo_jogo" => Act::GameMode,
            "silenciar" => Act::Quiet,
            "saida_audio" => Act::AudioOut,
            "janelas" => Act::Windows,
            "tema_escuro" => Act::Dark,
            "tema_claro" => Act::Light,
            "brilho" => Act::Brightness(v.parse::<u8>().ok().filter(|p| (5..=100).contains(p))?),
            "oferecer_imagem" => Act::OfferImage,
            "mostrar_resultado" => Act::ShowResult,
            "aviso" => Act::Notice,
            "privacidade" => Act::Privacy,
            "economia" => Act::Eco,
            "pausar_musica" => Act::Pause,
            _ => return None,
        })
    }
}

pub fn hhmm(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub on: bool,
    pub when: Trigger,
    pub cond: Cond,
    pub acts: Vec<Act>,
    /// Texto do aviso personalizado.
    pub text: String,
}

impl Rule {
    pub fn new(when: Trigger, acts: &[Act]) -> Self {
        Self { on: false, when, cond: Cond::Always, acts: acts.to_vec(), text: String::new() }
    }

    /// "Abrir um jogo → Ativar o modo jogo + Silenciar notificações", já traduzido.
    pub fn title(&self) -> String {
        let acts: Vec<String> = self.acts.iter().map(|a| a.describe()).collect();
        let then = if acts.is_empty() { vitral_core::i18n::tr("Nada").into_owned() } else { acts.join(" + ") };
        format!("{} → {then}", self.when.describe())
    }

    fn to_line(&self) -> String {
        let acts: Vec<String> = self.acts.iter().map(|a| a.key()).collect();
        let text = self.text.replace(['|', '\n', '\r'], " ");
        format!("{}|{}|{}|{}|{}", self.on as u8, self.when.key(), self.cond.key(), acts.join(","), text)
    }

    fn from_line(line: &str) -> Option<Self> {
        let mut p = line.splitn(5, '|');
        let on = p.next()? == "1";
        let when = Trigger::parse(p.next()?)?;
        let cond = Cond::parse(p.next()?).unwrap_or(Cond::Always);
        let acts: Vec<Act> = p.next()?.split(',').filter_map(Act::parse).take(MAX_ACTS).collect();
        let text = p.next().unwrap_or("").trim().chars().take(120).collect();
        Some(Self { on, when, cond, acts, text })
    }
}

/// As receitas prontas (as da lista do pedido). Começam desligadas.
pub fn recipes() -> Vec<Rule> {
    let mut agent = Rule::new(Trigger::Agent, &[Act::Notice]);
    agent.text = "Tarefa concluída".into();
    vec![
        Rule::new(Trigger::Game, &[Act::GameMode, Act::Quiet]),
        Rule::new(Trigger::Audio, &[Act::AudioOut]),
        Rule::new(Trigger::Monitor, &[Act::Windows]),
        Rule::new(Trigger::Time(19 * 60), &[Act::Dark, Act::Brightness(50)]),
        Rule::new(Trigger::Image, &[Act::OfferImage]),
        Rule::new(Trigger::Conversion, &[Act::ShowResult]),
        agent,
        Rule::new(Trigger::Meeting, &[Act::Privacy]),
        Rule::new(Trigger::Battery(20), &[Act::Eco]),
    ]
}

/// O que as regras precisam saber na hora de decidir o "Se".
#[derive(Clone, Copy, Debug, Default)]
pub struct Ctx {
    pub on_battery: bool,
    pub music: bool,
    pub hour: u32,
    /// 0 = domingo … 6 = sábado.
    pub weekday: u32,
    /// Dia (para o horário disparar uma vez por dia).
    pub day: u32,
}

/// Efeitos de liga/desliga somados de todas as regras ativas agora.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Effects {
    pub game: bool,
    pub quiet: bool,
    pub privacy: bool,
    pub eco: bool,
}

/// Uma regra que disparou: o app executa as ações.
#[derive(Clone, Debug, PartialEq)]
pub struct Fired {
    pub rule: usize,
    pub acts: Vec<Act>,
    pub text: String,
}

#[derive(Default)]
pub struct Flow {
    pub rules: Vec<Rule>,
    /// Regras com ação de liga/desliga valendo agora (e até quando, se tiver prazo).
    active: Vec<(usize, Option<Instant>)>,
    /// Regras de estado ligadas agora (jogo, reunião, bateria).
    in_state: Vec<usize>,
    /// Último dia em que cada regra de horário disparou.
    fired_day: Vec<(usize, u32)>,
}

fn file() -> PathBuf {
    vitral_core::paths::data_dir().join("flow.txt")
}

impl Flow {
    /// Lê as regras (primeira vez: as receitas prontas, desligadas).
    pub fn load() -> Self {
        let read = |p: PathBuf| vitral_core::safefile::read_text(&p);
        let text = read(file()).or_else(|| read(file().with_extension("txt.bak")));
        let rules = match text {
            Some(t) => t.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).filter_map(Rule::from_line).collect(),
            None => recipes(),
        };
        Self { rules, ..Default::default() }
    }

    pub fn save(&self) {
        let mut out = String::from("# VitralNT Flow: ligada|quando|se|então|texto\n");
        for r in &self.rules {
            out.push_str(&r.to_line());
            out.push('\n');
        }
        let path = file();
        if vitral_core::safefile::read_text(&path).is_some() {
            let _ = std::fs::copy(&path, path.with_extension("txt.bak"));
        }
        if let Err(e) = vitral_core::safefile::write(&path, out) {
            log::warn!("flow: não deu para salvar as regras ({e})");
        }
    }

    /// Alguma regra ligada usa este tipo de "Quando"?
    pub fn wants(&self, t: Trigger) -> bool {
        self.rules.iter().any(|r| r.on && r.when.same_kind(t))
    }

    /// Alguma regra ligada usa esta ação?
    pub fn uses(&self, a: Act) -> bool {
        self.rules.iter().any(|r| r.on && r.acts.contains(&a))
    }

    /// As regras mudaram (editor): esquece estados e prazos das regras que não valem mais.
    pub fn rules_changed(&mut self) {
        let n = self.rules.len();
        let rules = &self.rules;
        let ok = |i: &usize| *i < n && rules[*i].on;
        self.active.retain(|(i, _)| ok(i));
        self.in_state.retain(|i| ok(i) && rules[*i].when.is_state());
        self.fired_day.retain(|(i, _)| *i < n);
    }

    fn fire(&mut self, i: usize, ctx: &Ctx, now: Instant) -> Option<Fired> {
        let r = self.rules.get(i)?;
        if !r.on || !r.cond.holds(ctx) {
            return None;
        }
        if r.acts.iter().any(|a| a.is_toggle()) {
            let until = if r.when.is_state() { None } else { Some(now + TOGGLE_FOR) };
            self.active.retain(|(x, _)| *x != i);
            self.active.push((i, until));
        }
        log::info!("flow: regra {} disparou ({})", i + 1, r.when.label());
        Some(Fired { rule: i, acts: r.acts.clone(), text: r.text.clone() })
    }

    /// Um momento aconteceu (fone, monitor, imagem, conversão, agente).
    pub fn event(&mut self, t: Trigger, ctx: &Ctx, now: Instant) -> Vec<Fired> {
        let idx: Vec<usize> = (0..self.rules.len()).filter(|&i| self.rules[i].when.same_kind(t) && !t.is_state()).collect();
        idx.into_iter().filter_map(|i| self.fire(i, ctx, now)).collect()
    }

    /// Um estado começou ou terminou (jogo, reunião).
    pub fn state(&mut self, t: Trigger, on: bool, ctx: &Ctx, now: Instant) -> Vec<Fired> {
        let idx: Vec<usize> = (0..self.rules.len()).filter(|&i| self.rules[i].when.same_kind(t)).collect();
        let mut out = Vec::new();
        for i in idx {
            let was = self.in_state.contains(&i);
            if on && !was {
                if let Some(f) = self.fire(i, ctx, now) {
                    self.in_state.push(i);
                    out.push(f);
                }
            } else if !on && was {
                self.in_state.retain(|x| *x != i);
                self.active.retain(|(x, _)| *x != i);
            }
        }
        out
    }

    /// Bateria mudou: cada regra tem o seu limite; volta ao ligar o carregador ou passar 3% acima.
    pub fn battery(&mut self, on_power: bool, percent: u8, ctx: &Ctx, now: Instant) -> Vec<Fired> {
        let mut out = Vec::new();
        for i in 0..self.rules.len() {
            let Trigger::Battery(limit) = self.rules[i].when else { continue };
            let was = self.in_state.contains(&i);
            if !was && !on_power && percent <= limit {
                if let Some(f) = self.fire(i, ctx, now) {
                    self.in_state.push(i);
                    out.push(f);
                }
            } else if was && (on_power || percent > limit.saturating_add(3)) {
                self.in_state.retain(|x| *x != i);
                self.active.retain(|(x, _)| *x != i);
            }
        }
        out
    }

    /// O relógio chegou a `minute` (minutos desde a meia-noite). Dispara cada horário uma vez por
    /// dia, até 2 h depois da hora (se o PC estava dormindo na hora marcada).
    pub fn time(&mut self, minute: u16, ctx: &Ctx, now: Instant) -> Vec<Fired> {
        let mut out = Vec::new();
        for i in 0..self.rules.len() {
            let Trigger::Time(m) = self.rules[i].when else { continue };
            if !self.rules[i].on || minute < m || minute >= m.saturating_add(120) {
                continue;
            }
            if self.fired_day.iter().any(|(x, d)| *x == i && *d == ctx.day) {
                continue;
            }
            self.fired_day.retain(|(x, _)| *x != i);
            self.fired_day.push((i, ctx.day));
            if let Some(f) = self.fire(i, ctx, now) {
                out.push(f);
            }
        }
        out
    }

    /// Minutos até o próximo horário de regra (para marcar o temporizador).
    pub fn minutes_to_next(&self, minute: u16) -> Option<u32> {
        self.rules
            .iter()
            .filter(|r| r.on)
            .filter_map(|r| if let Trigger::Time(m) = r.when { Some(m) } else { None })
            .map(|m| if m > minute { (m - minute) as u32 } else { (24 * 60 - minute + m) as u32 })
            .min()
    }

    /// Liga/desliga valendo agora. Também diz quando o próximo prazo vence.
    pub fn effects(&mut self, now: Instant) -> (Effects, Option<Instant>) {
        self.active.retain(|(_, until)| until.is_none_or(|u| u > now));
        let mut fx = Effects::default();
        for (i, _) in &self.active {
            for a in self.rules.get(*i).map_or(&[][..], |r| &r.acts[..]) {
                match a {
                    Act::GameMode => fx.game = true,
                    Act::Quiet => fx.quiet = true,
                    Act::Privacy => fx.privacy = true,
                    Act::Eco => fx.eco = true,
                    _ => {}
                }
            }
        }
        (fx, self.active.iter().filter_map(|(_, u)| *u).min())
    }

    /// "Testar agora": roda as ações sem esperar o "Quando" nem o "Se"; liga/desliga dura 15 s.
    pub fn test(&mut self, i: usize, now: Instant) -> Option<Fired> {
        let r = self.rules.get(i)?;
        if r.acts.iter().any(|a| a.is_toggle()) {
            self.active.retain(|(x, _)| *x != i);
            self.active.push((i, Some(now + Duration::from_secs(15))));
        }
        Some(Fired { rule: i, acts: r.acts.clone(), text: r.text.clone() })
    }

    /// Desliga na hora tudo o que as regras ligaram (pela ilha ou ao desligar o Flow).
    pub fn clear_effects(&mut self) {
        self.active.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on(mut r: Rule) -> Rule {
        r.on = true;
        r
    }

    #[test]
    fn rules_survive_the_file_format() {
        let mut r = on(Rule::new(Trigger::Time(19 * 60 + 30), &[Act::Dark, Act::Brightness(50), Act::Notice]));
        r.cond = Cond::Weekdays;
        r.text = "Hora de | parar\nagora".into();
        let back = Rule::from_line(&r.to_line()).unwrap();
        assert_eq!(back.when, Trigger::Time(19 * 60 + 30));
        assert_eq!(back.cond, Cond::Weekdays);
        assert_eq!(back.acts, vec![Act::Dark, Act::Brightness(50), Act::Notice]);
        assert_eq!(back.text, "Hora de   parar agora");
        assert!(back.on);
        for r in recipes() {
            assert_eq!(Rule::from_line(&r.to_line()).unwrap(), r);
        }
        assert!(Rule::from_line("1|hora:9999|sempre|aviso|").is_none());
    }

    #[test]
    fn states_turn_effects_on_and_back_off() {
        let mut f = Flow { rules: vec![on(Rule::new(Trigger::Game, &[Act::GameMode, Act::Quiet]))], ..Default::default() };
        let ctx = Ctx::default();
        let t = Instant::now();
        assert_eq!(f.state(Trigger::Game, true, &ctx, t).len(), 1);
        // O mesmo estado de novo não dispara outra vez.
        assert!(f.state(Trigger::Game, true, &ctx, t).is_empty());
        let (fx, until) = f.effects(t);
        assert!(fx.game && fx.quiet && until.is_none());
        f.state(Trigger::Game, false, &ctx, t);
        assert_eq!(f.effects(t).0, Effects::default());
    }

    #[test]
    fn moments_expire_and_conditions_filter() {
        let mut r = on(Rule::new(Trigger::Agent, &[Act::Quiet, Act::Notice]));
        r.cond = Cond::OnBattery;
        let mut f = Flow { rules: vec![r], ..Default::default() };
        let t = Instant::now();
        assert!(f.event(Trigger::Agent, &Ctx::default(), t).is_empty());
        let ctx = Ctx { on_battery: true, ..Default::default() };
        assert_eq!(f.event(Trigger::Agent, &ctx, t)[0].acts, vec![Act::Quiet, Act::Notice]);
        assert!(f.effects(t).0.quiet);
        assert!(!f.effects(t + TOGGLE_FOR + Duration::from_secs(1)).0.quiet);
    }

    #[test]
    fn battery_and_time_fire_once() {
        let mut f = Flow {
            rules: vec![on(Rule::new(Trigger::Battery(20), &[Act::Eco])), on(Rule::new(Trigger::Time(19 * 60), &[Act::Dark]))],
            ..Default::default()
        };
        let t = Instant::now();
        let ctx = Ctx { day: 5, ..Default::default() };
        assert!(f.battery(false, 25, &ctx, t).is_empty());
        assert_eq!(f.battery(false, 20, &ctx, t).len(), 1);
        assert!(f.battery(false, 18, &ctx, t).is_empty());
        assert!(f.effects(t).0.eco);
        f.battery(false, 22, &ctx, t);
        assert!(f.effects(t).0.eco, "precisa subir mais de 3% para voltar");
        f.battery(true, 22, &ctx, t);
        assert!(!f.effects(t).0.eco);

        assert!(f.time(18 * 60 + 59, &ctx, t).is_empty());
        assert_eq!(f.time(19 * 60 + 40, &ctx, t).len(), 1);
        assert!(f.time(19 * 60 + 41, &ctx, t).is_empty());
        assert!(f.time(22 * 60, &Ctx { day: 6, ..ctx }, t).is_empty(), "passou das 2 h de folga");
        assert_eq!(f.minutes_to_next(18 * 60), Some(60));
        assert_eq!(f.minutes_to_next(20 * 60), Some(23 * 60));
    }

    #[test]
    fn disabled_rules_do_nothing() {
        let mut f = Flow { rules: recipes(), ..Default::default() };
        let t = Instant::now();
        assert!(f.state(Trigger::Game, true, &Ctx::default(), t).is_empty());
        assert!(f.event(Trigger::Image, &Ctx::default(), t).is_empty());
        assert!(!f.wants(Trigger::Image));
    }
}
