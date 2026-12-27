//! Vitral Flow dentro do app: recebe os avisos, roda as ações e monta a página de configurações.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::PCWSTR;

use super::App;
use crate::flow::{Act, Cond, Fired, Rule, Trigger};
use crate::island::Popup;
use crate::preferences::FlowRow;
use vitral_core::i18n::tr;

/// Horário das regras (temporizador de uma vez, marcado para o próximo minuto escolhido).
pub(super) const TIMER_FLOW_TIME: usize = 40;
/// Prazo de uma ação de liga/desliga vencendo.
pub(super) const TIMER_FLOW_FX: usize = 41;
/// Devolver as janelas depois que os monitores assentam.
pub(super) const TIMER_FLOW_LAYOUT: usize = 42;

/// O que acompanhou o aviso (para as ações que precisam de um arquivo ou aparelho).
pub(super) enum Payload {
    None,
    Audio(String),
    Image(PathBuf),
    Files(Vec<PathBuf>),
    Agent(String),
}

/// Campos do editor, na ordem em que aparecem.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    On,
    When,
    Param,
    Cond,
    Act(usize),
    Text,
    Test,
    Delete,
    Done,
}

fn fields(r: &Rule) -> Vec<Field> {
    let mut v = vec![Field::On, Field::When];
    if matches!(r.when, Trigger::Time(_) | Trigger::Battery(_)) {
        v.push(Field::Param);
    }
    v.push(Field::Cond);
    for i in 0..crate::flow::MAX_ACTS {
        v.push(Field::Act(i));
        if i >= r.acts.len() {
            break;
        }
    }
    if r.acts.contains(&Act::Notice) {
        v.push(Field::Text);
    }
    v.extend([Field::Test, Field::Delete, Field::Done]);
    v
}

fn local_ctx() -> (u16, u32, u32, u32) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let minute = t.wHour * 60 + t.wMinute;
    let day = t.wYear as u32 * 10_000 + t.wMonth as u32 * 100 + t.wDay as u32;
    (minute, t.wHour as u32, t.wDayOfWeek as u32, day)
}

fn file_name(p: &std::path::Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Abre o Explorer com o arquivo marcado.
fn reveal(p: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", p.display())).spawn();
}

/// Tema do Windows (apps e sistema) claro ou escuro, e avisa todos os programas.
pub(super) fn set_windows_theme(light: bool) {
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RegSetKeyValueW};
        let key = windows_core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let v: u32 = light as u32;
        for name in [windows_core::w!("AppsUseLightTheme"), windows_core::w!("SystemUsesLightTheme")] {
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_DWORD.0, Some(&v as *const u32 as *const _), 4);
        }
        let area = windows_core::w!("ImmersiveColorSet");
        let mut out = 0usize;
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(area.as_ptr() as isize), SMTO_ABORTIFHUNG, 300, Some(&mut out));
    });
}

/// Brilho da tela do notebook e dos monitores externos (DDC/CI), fora da thread da tela.
pub(super) fn set_brightness(percent: u8) {
    std::thread::spawn(move || {
        let p = percent as u32;
        let _ = vitral_system::brightness::set_internal(p);
        for h in crate::sys::monitors() {
            let _ = vitral_system::brightness::ddc_set(h, p);
        }
    });
}

/// Move a imagem para Imagens\Baixadas\AAAA-MM (sem sobrescrever). Devolve o lugar novo.
fn organize(p: &std::path::Path) -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let pictures = unsafe {
        let w = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None).ok()?;
        let s = w.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(w.0 as *const _));
        PathBuf::from(s?)
    };
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let dir = pictures.join(tr("Baixadas").as_ref()).join(format!("{:04}-{:02}", t.wYear, t.wMonth));
    std::fs::create_dir_all(&dir).ok()?;
    let name = p.file_name()?;
    let mut dest = dir.join(name);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let mut n = 2;
    while dest.exists() {
        dest = dir.join(format!("{stem} ({n}).{ext}"));
        n += 1;
    }
    std::fs::rename(p, &dest).or_else(|_| std::fs::copy(p, &dest).and_then(|_| std::fs::remove_file(p))).ok()?;
    Some(dest)
}

impl App {
    /// Lê as regras e liga só o que elas pedem.
    pub(super) fn flow_init(&mut self) {
        self.flow_on = self.settings.get_bool("flow", true);
        self.flow_monitors = crate::sys::monitors().len();
        self.flow_apply();
        // Ligou o PC depois do horário ou já com a bateria baixa: vale também.
        self.flow_clock_changed();
        self.flow_battery();
    }

    fn flow_wants(&self, t: Trigger) -> bool {
        self.flow_on && self.flow.wants(t)
    }

    pub(super) fn flow_wants_images(&self) -> bool {
        self.flow_wants(Trigger::Image)
    }

    /// As regras ou o liga/desliga mudaram: ajusta vigias, horário e efeitos.
    fn flow_apply(&mut self) {
        self.flow.rules_changed();
        if !self.flow_on {
            self.flow.clear_effects();
        }
        crate::activity::configure(self.hwnd, self.island_activities, self.flow_wants_images());
        if !(self.flow_on && self.flow.uses(Act::Windows)) {
            self.layouts.clear();
        } else if !self.layouts.knows_current() {
            self.layouts.remember();
        }
        self.flow_arm_time();
        self.flow_refresh_fx();
    }

    fn flow_ctx(&self) -> crate::flow::Ctx {
        let (_, hour, weekday, day) = local_ctx();
        crate::flow::Ctx { on_battery: self.power.is_some_and(|(ac, _)| !ac), music: self.island.media_playing, hour, weekday, day }
    }

    fn flow_arm_time(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_FLOW_TIME);
        }
        if !self.flow_on {
            return;
        }
        let (minute, ..) = local_ctx();
        if let Some(m) = self.flow.minutes_to_next(minute) {
            // Acorda no começo do minuto certo (com 1 s de folga).
            let secs_into = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wSecond as u32;
            let ms = (m * 60).saturating_sub(secs_into) * 1000 + 1000;
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_FLOW_TIME, ms.max(1000), None);
            }
        }
    }

    /// Liga/desliga valendo: modo jogo, silêncio, privacidade e economia.
    pub(super) fn flow_refresh_fx(&mut self) {
        let (fx, next) = self.flow.effects(Instant::now());
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_FLOW_FX);
            if let Some(t) = next {
                let ms = t.saturating_duration_since(Instant::now()).as_millis().min(u32::MAX as u128) as u32;
                let _ = SetTimer(Some(self.hwnd), TIMER_FLOW_FX, ms.max(200), None);
            }
        }
        if fx == self.flow_fx {
            return;
        }
        let old = std::mem::replace(&mut self.flow_fx, fx);
        log::info!("flow: efeitos {fx:?}");
        if old.game != fx.game {
            let want = (self.hidden_fullscreen && self.settings.get_bool("modo_jogo", true)) || fx.game;
            if want != self.game_mode {
                self.set_game_mode(want);
            }
        }
        if old.eco != fx.eco {
            self.update_capture();
            self.sync_desktop();
            self.redraw_everything();
        }
    }

    // ---------- avisos que chegam ----------

    pub(super) fn flow_game(&mut self, game: bool) {
        if game == self.flow_game || !self.flow_on {
            self.flow_game = game;
            return;
        }
        self.flow_game = game;
        let ctx = self.flow_ctx();
        let fired = self.flow.state(Trigger::Game, game, &ctx, Instant::now());
        self.flow_run(fired, Payload::None);
    }

    pub(super) fn flow_meeting(&mut self, on: bool) {
        if on == self.flow_meeting || !self.flow_on {
            self.flow_meeting = on;
            return;
        }
        self.flow_meeting = on;
        let ctx = self.flow_ctx();
        let fired = self.flow.state(Trigger::Meeting, on, &ctx, Instant::now());
        self.flow_run(fired, Payload::None);
    }

    pub(super) fn flow_battery(&mut self) {
        let Some((ac, pct)) = self.power else { return };
        if !self.flow_on {
            return;
        }
        let ctx = self.flow_ctx();
        let fired = self.flow.battery(ac, pct, &ctx, Instant::now());
        self.flow_run(fired, Payload::None);
    }

    pub(super) fn flow_event(&mut self, t: Trigger, payload: Payload) {
        if !self.flow_wants(t) {
            return;
        }
        let ctx = self.flow_ctx();
        let fired = self.flow.event(t, &ctx, Instant::now());
        self.flow_run(fired, payload);
    }

    /// Um aparelho de som ficou disponível (só saídas contam; o Windows repete o aviso).
    pub(super) fn flow_audio_arrived(&mut self, id: String) {
        if !self.flow_wants(Trigger::Audio) {
            return;
        }
        let now = Instant::now();
        if self.flow_last_arrival.as_ref().is_some_and(|(i, t)| *i == id || now.duration_since(*t) < Duration::from_secs(3)) {
            return;
        }
        let Some(out) = vitral_system::audio::outputs().into_iter().find(|o| o.id == id) else { return };
        self.flow_last_arrival = Some((id.clone(), now));
        log::info!("flow: saída de som conectada ({})", out.name);
        self.flow_event(Trigger::Audio, Payload::Audio(id));
    }

    /// Monitores mudaram: monitor novo dispara as regras; as janelas voltam depois que assentam.
    pub(super) fn flow_display_changed(&mut self) {
        let n = crate::sys::monitors().len();
        let more = n > self.flow_monitors;
        self.flow_monitors = n;
        // Enquanto os monitores assentam, não guarda a bagunça por cima do que estava bom.
        self.layout_hold = Some(Instant::now() + Duration::from_secs(6));
        if more {
            self.flow_event(Trigger::Monitor, Payload::None);
        }
    }

    /// Uma janela mudou de lugar ou outra veio para a frente: guarda a organização (no máximo a cada 20 s).
    pub(super) fn flow_windows_moved(&mut self, now: Instant) {
        if !(self.flow_on && self.flow.uses(Act::Windows)) {
            return;
        }
        if self.layout_hold.is_some_and(|t| now < t) || self.layout_saved.is_some_and(|t| now.duration_since(t) < Duration::from_secs(20)) {
            return;
        }
        self.layout_saved = Some(now);
        self.layouts.remember();
    }

    pub(super) fn flow_timer(&mut self, id: usize) {
        match id {
            TIMER_FLOW_TIME => {
                let (minute, ..) = local_ctx();
                let ctx = self.flow_ctx();
                let fired = self.flow.time(minute, &ctx, Instant::now());
                self.flow_run(fired, Payload::None);
                self.flow_arm_time();
            }
            TIMER_FLOW_FX => self.flow_refresh_fx(),
            TIMER_FLOW_LAYOUT => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_FLOW_LAYOUT);
                }
                self.layout_hold = None;
                let n = self.layouts.restore();
                log::info!("flow: {n} janela(s) de volta ao lugar");
                if n > 0 {
                    self.flow_popup(tr("Janelas organizadas").into_owned(), format!("{n} {}", tr("de volta ao lugar")), None);
                }
            }
            _ => {}
        }
    }

    /// O relógio do Windows mudou ou o PC acordou: confere os horários de novo.
    pub(super) fn flow_clock_changed(&mut self) {
        if !self.flow_on {
            return;
        }
        let (minute, ..) = local_ctx();
        let ctx = self.flow_ctx();
        let fired = self.flow.time(minute, &ctx, Instant::now());
        self.flow_run(fired, Payload::None);
        self.flow_arm_time();
    }

    // ---------- ações ----------

    pub(super) fn flow_popup(&mut self, title: String, text: String, path: Option<PathBuf>) {
        self.island.show_popup(Popup::Flow { title, text, path }, Instant::now());
        self.raise();
        self.set_visible_state();
        self.dirty = true;
    }

    pub(super) fn flow_run(&mut self, fired: Vec<Fired>, payload: Payload) {
        if fired.is_empty() {
            return;
        }
        for f in fired {
            let title = self.flow.rules.get(f.rule).map(|r| r.title()).unwrap_or_default();
            let mut shown = false;
            for a in &f.acts {
                match *a {
                    Act::AudioOut => {
                        if let Payload::Audio(id) = &payload {
                            if !vitral_system::audio::set_default(id) {
                                log::warn!("flow: não deu para trocar a saída de som");
                            }
                        }
                    }
                    Act::Windows => unsafe {
                        // Espera os monitores assentarem antes de mexer nas janelas.
                        let _ = SetTimer(Some(self.hwnd), TIMER_FLOW_LAYOUT, 2500, None);
                    },
                    Act::Dark => set_windows_theme(false),
                    Act::Light => set_windows_theme(true),
                    Act::Brightness(p) => set_brightness(p),
                    Act::Pause => {
                        if self.island.media_playing {
                            if let Some(m) = &self.media {
                                m.send(vitral_media::Command::PlayPause);
                            }
                        }
                    }
                    Act::OfferImage => {
                        if let Payload::Image(p) = &payload {
                            self.island.show_popup(Popup::Offer { path: p.clone(), name: file_name(p) }, Instant::now());
                            self.raise();
                            self.set_visible_state();
                            self.dirty = true;
                            shown = true;
                        }
                    }
                    Act::ShowResult => {
                        let file = match &payload {
                            Payload::Files(v) => v.first().cloned(),
                            Payload::Image(p) => Some(p.clone()),
                            _ => None,
                        };
                        if let Some(p) = file {
                            let head = if matches!(payload, Payload::Files(_)) { "Conversão pronta" } else { "Imagem baixada" };
                            self.flow_popup(tr(head).into_owned(), file_name(&p), Some(p));
                            shown = true;
                        }
                    }
                    Act::Notice => {
                        let head = if f.text.trim().is_empty() { tr("Aviso").into_owned() } else { f.text.clone() };
                        let detail = match &payload {
                            Payload::Agent(name) => name.clone(),
                            Payload::Files(v) => v.first().map(|p| file_name(p)).unwrap_or_default(),
                            Payload::Image(p) => file_name(p),
                            _ => title.clone(),
                        };
                        self.flow_popup(head, detail, None);
                        unsafe {
                            let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONASTERISK);
                        }
                        shown = true;
                    }
                    Act::GameMode | Act::Quiet | Act::Privacy | Act::Eco => {}
                }
            }
            if !shown {
                self.flow_popup("VitralNT Flow".into(), title, None);
            }
        }
        self.flow_refresh_fx();
    }

    /// Clique num aviso do Flow na ilha. Devolve se tratou.
    pub(super) fn click_flow_popup(&mut self, x: f32, y: f32) -> bool {
        match self.island.popup.clone() {
            Some((Popup::Offer { path, .. }, _)) => {
                let (w, _) = self.win_size();
                let shape = self.island.visible(w, self.scale);
                let [conv, org] = crate::draw::offer_buttons(shape, self.scale);
                if crate::draw::hit(&conv, x, y) {
                    self.island.popup = None;
                    let mut at = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut at);
                    }
                    self.open_converter(vec![path], at, false, false);
                } else if crate::draw::hit(&org, x, y) {
                    self.island.popup = None;
                    match organize(&path) {
                        Some(dest) => {
                            let folder = dest.parent().map(|d| d.display().to_string()).unwrap_or_default();
                            self.flow_popup(tr("Imagem organizada").into_owned(), folder, Some(dest));
                        }
                        None => self.flow_popup(tr("Não deu para mover a imagem").into_owned(), file_name(&path), None),
                    }
                } else {
                    return false;
                }
                self.dirty = true;
                true
            }
            Some((Popup::Flow { path: Some(p), .. }, _)) => {
                self.island.popup = None;
                if p == std::path::Path::new(crate::updates::PAGE) {
                    crate::apps::launch(crate::updates::PAGE);
                } else {
                    reveal(&p);
                }
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    // ---------- configurações ----------

    pub(super) fn flow_rows(&self) -> (Vec<FlowRow>, Option<Vec<FlowRow>>) {
        let state = |on: bool| if on { "Ligado" } else { "Desligado" }.to_string();
        let list = self
            .flow
            .rules
            .iter()
            .map(|r| FlowRow {
                title: r.title(),
                hint: if r.cond == Cond::Always { tr("Clique para editar").into_owned() } else { format!("{} · {}", tr(r.cond.label()), tr("clique para editar")) },
                value: state(r.on),
                text: false,
            })
            .collect();
        let editor = self.flow_editing.and_then(|i| self.flow.rules.get(i)).map(|r| {
            fields(r)
                .into_iter()
                .map(|f| {
                    let row = |title: &str, hint: &str, value: String| FlowRow { title: tr(title).into_owned(), hint: tr(hint).into_owned(), value, text: false };
                    match f {
                        Field::On => row("Automação ligada", "Desligada, ela fica guardada sem fazer nada.", state(r.on)),
                        Field::When => row("Quando", "O que dispara a automação.", tr(r.when.label()).into_owned()),
                        Field::Param => match r.when {
                            Trigger::Time(m) => row("Horário", "Uma vez por dia (até 2 h depois, se o PC estava dormindo).", crate::flow::hhmm(m)),
                            Trigger::Battery(p) => row("Nível da bateria", "Fora da tomada. Volta ao ligar o carregador.", format!("{p}%")),
                            _ => row("", "", String::new()),
                        },
                        Field::Cond => row("Se", "Condição para valer.", tr(r.cond.label()).into_owned()),
                        Field::Act(i) => {
                            let value = r.acts.get(i).map_or_else(|| tr("Nada").into_owned(), |a| a.describe());
                            if i == 0 {
                                row("Então", "O que fazer.", value)
                            } else {
                                row("E também", "Outra ação (opcional).", value)
                            }
                        }
                        Field::Text => FlowRow { title: tr("Texto do aviso").into_owned(), hint: tr("Aparece na ilha, com um som.").into_owned(), value: r.text.clone(), text: true },
                        Field::Test => row("Testar agora", "Roda as ações uma vez, sem esperar.", String::new()),
                        Field::Delete => row("Apagar automação", "Some da lista.", String::new()),
                        Field::Done => row("Pronto", "Volta para a lista.", String::new()),
                    }
                })
                .collect()
        });
        (list, editor)
    }

    /// Menu no mouse; devolve o índice escolhido.
    fn flow_menu(&self, items: &[(String, bool)]) -> Option<usize> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (i, (label, checked)) in items.iter().enumerate() {
                let w: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
                let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(w.as_ptr()));
            }
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let owner = crate::preferences::hwnd().unwrap_or(self.hwnd);
            let _ = SetForegroundWindow(owner);
            let cmd = crate::menu::track(menu, TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN, p.x, p.y, owner);
            let _ = DestroyMenu(menu);
            cmd.checked_sub(1)
        }
    }

    fn flow_changed(&mut self) {
        self.flow.save();
        self.flow_apply();
        self.sync_preferences();
    }

    /// Botões fixos da página do Flow.
    pub(super) fn flow_action(&mut self, action: crate::preferences::Action) {
        use crate::preferences::Action;
        match action {
            Action::Flow => {
                self.flow_on = !self.flow_on;
                self.settings.set_bool("flow", self.flow_on);
                self.save_settings();
                log::info!("flow {}", if self.flow_on { "ligado" } else { "desligado" });
            }
            Action::FlowNew => {
                let mut r = Rule::new(Trigger::Time(9 * 60), &[Act::Notice]);
                r.on = true;
                r.text = tr("Lembrete").into_owned();
                self.flow.rules.push(r);
                self.flow_editing = Some(self.flow.rules.len() - 1);
            }
            Action::FlowRecipes => {
                for r in crate::flow::recipes() {
                    if !self.flow.rules.iter().any(|x| x.when.same_kind(r.when) && x.acts == r.acts) {
                        self.flow.rules.push(r);
                    }
                }
            }
            _ => return,
        }
        self.flow_changed();
    }

    /// Cliques nas regras e no editor (ids a partir de `FLOW_RULE`).
    pub(super) fn flow_pref(&mut self, id: usize, lp: LPARAM) {
        use crate::preferences::{FLOW_FIELD, FLOW_RULE, FLOW_SWITCH, FLOW_TEXT};
        if id == FLOW_TEXT {
            let text = unsafe { *Box::from_raw(lp.0 as *mut String) };
            if let Some(r) = self.flow_editing.and_then(|i| self.flow.rules.get_mut(i)) {
                r.text = text.trim().chars().take(120).collect();
                self.flow_changed();
            }
            return;
        }
        if (FLOW_RULE..FLOW_SWITCH).contains(&id) {
            if id - FLOW_RULE < self.flow.rules.len() {
                self.flow_editing = Some(id - FLOW_RULE);
                self.sync_preferences();
            }
            return;
        }
        if (FLOW_SWITCH..FLOW_FIELD).contains(&id) {
            if let Some(r) = self.flow.rules.get_mut(id - FLOW_SWITCH) {
                r.on = !r.on;
                self.flow_changed();
            }
            return;
        }
        let Some(i) = self.flow_editing.filter(|i| *i < self.flow.rules.len()) else { return };
        let Some(&field) = fields(&self.flow.rules[i]).get(id - FLOW_FIELD) else { return };
        let r = self.flow.rules[i].clone();
        match field {
            Field::On => self.flow.rules[i].on = !r.on,
            Field::When => {
                let items: Vec<(String, bool)> = Trigger::CHOICES.iter().map(|t| (tr(t.label()).into_owned(), t.same_kind(r.when))).collect();
                let Some(k) = self.flow_menu(&items) else { return };
                let t = Trigger::CHOICES[k];
                if !t.same_kind(r.when) {
                    self.flow.rules[i].when = t;
                }
            }
            Field::Param => match r.when {
                Trigger::Time(m) => {
                    let opts: Vec<u16> = (0..48).map(|h| h * 30).collect();
                    let items: Vec<(String, bool)> = opts.iter().map(|o| (crate::flow::hhmm(*o), *o == m)).collect();
                    let Some(k) = self.flow_menu(&items) else { return };
                    self.flow.rules[i].when = Trigger::Time(opts[k]);
                }
                Trigger::Battery(p) => {
                    let opts = [5u8, 10, 15, 20, 25, 30, 40, 50];
                    let items: Vec<(String, bool)> = opts.iter().map(|o| (format!("{o}%"), *o == p)).collect();
                    let Some(k) = self.flow_menu(&items) else { return };
                    self.flow.rules[i].when = Trigger::Battery(opts[k]);
                }
                _ => return,
            },
            Field::Cond => {
                let items: Vec<(String, bool)> = Cond::ALL.iter().map(|c| (tr(c.label()).into_owned(), *c == r.cond)).collect();
                let Some(k) = self.flow_menu(&items) else { return };
                self.flow.rules[i].cond = Cond::ALL[k];
            }
            Field::Act(slot) => {
                let mut items: Vec<(String, bool)> = Act::CHOICES.iter().map(|a| (a.describe(), r.acts.get(slot) == Some(a))).collect();
                if slot > 0 {
                    items.push((tr("Nada").into_owned(), r.acts.get(slot).is_none()));
                }
                let Some(k) = self.flow_menu(&items) else { return };
                let acts = &mut self.flow.rules[i].acts;
                match Act::CHOICES.get(k) {
                    Some(a) if slot < acts.len() => acts[slot] = *a,
                    Some(a) => acts.push(*a),
                    None if slot < acts.len() => {
                        acts.remove(slot);
                    }
                    None => {}
                }
            }
            Field::Text => return,
            Field::Test => {
                if let Some(f) = self.flow.test(i, Instant::now()) {
                    let payload = match r.when {
                        Trigger::Agent => Payload::Agent("Agente de teste".into()),
                        _ => Payload::None,
                    };
                    self.flow_run(vec![f], payload);
                }
                return;
            }
            Field::Delete => {
                self.flow.rules.remove(i);
                self.flow_editing = None;
            }
            Field::Done => self.flow_editing = None,
        }
        self.flow_changed();
    }

    /// Fechou as configurações: o editor fecha junto.
    pub(super) fn flow_prefs_closed(&mut self) {
        self.flow_editing = None;
    }
}
