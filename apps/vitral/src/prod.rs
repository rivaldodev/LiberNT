//! Produtividade no app: Pomodoro, tarefas, notas, lembretes, clima e agenda.
//!
//! Existe só enquanto a barra superior está ligada. Clima e agenda são buscados numa
//! thread de trabalho (WinHTTP) a cada 30 min; o resultado chega por WM_APP_PROD.

use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use vitral_core::http;
use vitral_core::settings::Settings;
use vitral_productivity::ics::{Calendar, Occurrence};
use vitral_productivity::pomodoro::{Config, Pomodoro};
use vitral_productivity::store::{Reminder, Store};
use vitral_productivity::time;
use vitral_productivity::weather::{self, Weather};

/// Chegaram dados do clima ou da agenda.
pub const WM_APP_PROD: u32 = WM_APP + 44;

const UA: &str = "VitralNT/0.1 (app de desktop para Windows)";
const REFRESH: Duration = Duration::from_secs(30 * 60);

#[derive(Default)]
pub struct Shared {
    pub weather: Option<Weather>,
    /// Nome do lugar do clima ("Curitiba, Paraná" ou "Sua localização").
    pub place: String,
    pub weather_err: Option<String>,
    /// Sem cidade escolhida e sem localização do Windows: a barra convida a escolher.
    pub need_city: bool,
    /// Coordenadas achadas pela thread (o app grava na configuração).
    pub found: Option<(f64, f64, String)>,
    pub agenda: Calendar,
    pub agenda_err: Option<String>,
    pub agenda_ok: bool,
    /// Eventos do calendário do Windows (minutos locais); vazio fora do pacote MSIX.
    pub system: Vec<Occurrence>,
}

const NEED_CITY: &str = "defina sua cidade";

pub struct Prod {
    pub store: Store,
    pub pomo: Pomodoro,
    pub shared: Arc<Mutex<Shared>>,
    notify: isize,
    weather_at: Option<Instant>,
    agenda_at: Option<Instant>,
    busy_weather: Arc<AtomicBool>,
    busy_agenda: Arc<AtomicBool>,
    busy_system: Arc<AtomicBool>,
    day: i64,
    /// Já tentou a localização do Windows nesta execução.
    geo_tried: bool,
    pub dirty_store: bool,
}

/// Minutos locais agora.
pub fn now_min() -> i64 {
    let t = unsafe { GetLocalTime() };
    time::to_min(t.wYear as i32, t.wMonth as u32, t.wDay as u32, t.wHour as u32, t.wMinute as u32)
}

/// Converte minutos UTC em minutos locais (com horário de verão, se houver).
pub fn utc_to_local(m: i64) -> i64 {
    let (y, mo, d, hh, mi) = time::from_min(m);
    let utc = SYSTEMTIME { wYear: y as u16, wMonth: mo as u16, wDay: d as u16, wHour: hh as u16, wMinute: mi as u16, ..Default::default() };
    let mut loc = SYSTEMTIME::default();
    if unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc) }.is_ok() {
        time::to_min(loc.wYear as i32, loc.wMonth as u32, loc.wDay as u32, loc.wHour as u32, loc.wMinute as u32)
    } else {
        m
    }
}

fn get_u32(s: &Settings, k: &str, d: u32, max: u32) -> u32 {
    s.get(k).and_then(|v| v.trim().parse().ok()).filter(|v| (1..=max).contains(v)).unwrap_or(d)
}

impl Prod {
    pub fn new(settings: &Settings, notify: HWND) -> Self {
        let cfg = Config {
            focus: get_u32(settings, "pomodoro_foco", 25, 180),
            short: get_u32(settings, "pomodoro_pausa", 5, 60),
            long: get_u32(settings, "pomodoro_pausa_longa", 15, 120),
            every: get_u32(settings, "pomodoro_ciclos", 4, 12),
        };
        let store = Store::load(vitral_core::paths::data_dir().join("produtividade.txt"));
        let n = |k: usize, um: &str, varios: &str| format!("{k} {}", if k == 1 { um } else { varios });
        log::info!(
            "produtividade: {}, {}, {}",
            n(store.tasks.len(), "tarefa", "tarefas"),
            n(store.notes.len(), "nota", "notas"),
            n(store.reminders.iter().filter(|r| !r.done).count(), "lembrete", "lembretes")
        );
        Self {
            store,
            pomo: Pomodoro::new(cfg),
            shared: Arc::new(Mutex::new(Shared::default())),
            notify: notify.0 as isize,
            weather_at: None,
            agenda_at: None,
            busy_weather: Arc::new(AtomicBool::new(false)),
            busy_agenda: Arc::new(AtomicBool::new(false)),
            busy_system: Arc::new(AtomicBool::new(false)),
            day: now_min().div_euclid(1440),
            geo_tried: false,
            dirty_store: false,
        }
    }

    pub fn save_pomodoro(&self, settings: &mut Settings) {
        let c = self.pomo.cfg;
        settings.set("pomodoro_foco", &c.focus.to_string());
        settings.set("pomodoro_pausa", &c.short.to_string());
        settings.set("pomodoro_pausa_longa", &c.long.to_string());
        settings.set("pomodoro_ciclos", &c.every.to_string());
        let _ = settings.save();
    }

    pub fn save_store(&mut self) {
        if self.dirty_store {
            self.store.save();
            self.dirty_store = false;
        }
    }

    /// A cada poucos segundos: vira o dia, busca clima e agenda quando vencer.
    pub fn tick(&mut self, settings: &mut Settings) {
        let today = now_min().div_euclid(1440);
        if today != self.day {
            self.day = today;
            self.pomo.done = 0;
        }
        // Coordenadas achadas pela busca: guarda para não procurar de novo.
        let found = self.shared.lock().unwrap().found.take();
        if let Some((lat, lon, name)) = found {
            settings.set("clima_lat", &format!("{lat:.3}"));
            settings.set("clima_lon", &format!("{lon:.3}"));
            settings.set("clima_lugar", &name);
            let _ = settings.save();
        }
        let now = Instant::now();
        // Sem cidade não há o que buscar: espera a pessoa escolher (antes tentava a cada 30 min).
        let waiting = self.shared.lock().unwrap().need_city && settings.get("clima_cidade").unwrap_or("").trim().is_empty();
        if !waiting && settings.get_bool("clima", true) && self.weather_at.is_none_or(|t| now.duration_since(t) >= REFRESH) {
            self.refresh_weather(settings);
        }
        if self.agenda_at.is_none_or(|t| now.duration_since(t) >= REFRESH) {
            self.refresh_agenda(settings);
        }
    }

    /// Tempo de agora na cidade (código WMO), se já chegou.
    pub fn weather_code(&self) -> Option<u32> {
        self.shared.lock().ok()?.weather.as_ref().map(|w| w.code)
    }

    pub fn refresh_weather(&mut self, settings: &Settings) {
        if self.busy_weather.swap(true, SeqCst) {
            return;
        }
        self.weather_at = Some(Instant::now());
        let city = settings.get("clima_cidade").unwrap_or("").trim().to_string();
        let mut coords = match (settings.get("clima_lat"), settings.get("clima_lon")) {
            (Some(a), Some(b)) => a.parse::<f64>().ok().zip(b.parse::<f64>().ok()),
            _ => None,
        };
        let mut place = settings.get("clima_lugar").unwrap_or("").to_string();
        // Cidade nova (as coordenadas guardadas eram de outra): procura de novo.
        if !city.is_empty() && !place.to_lowercase().starts_with(&city.to_lowercase()) {
            coords = None;
        }
        let try_geo = city.is_empty() && coords.is_none() && !self.geo_tried;
        self.geo_tried |= try_geo;
        let (shared, busy, notify) = (self.shared.clone(), self.busy_weather.clone(), self.notify);
        std::thread::spawn(move || {
            let result = (|| -> Result<(Weather, String, Option<(f64, f64, String)>), String> {
                let mut found = None;
                if coords.is_none() && !city.is_empty() {
                    let (st, body) = http::get(weather::GEO_HOST, &weather::geocode_path(&city), UA).map_err(|_| "sem internet".to_string())?;
                    let r = (st == 200).then(|| weather::parse_geocode(&String::from_utf8_lossy(&body))).flatten();
                    let (lat, lon, name) = r.ok_or_else(|| format!("não achei a cidade \"{city}\""))?;
                    coords = Some((lat, lon));
                    place = name.clone();
                    found = Some((lat, lon, name));
                }
                if coords.is_none() && try_geo {
                    if let Some((lat, lon)) = geolocate() {
                        coords = Some((lat, lon));
                        place = "Sua localização".into();
                        found = Some((lat, lon, place.clone()));
                    }
                }
                let (lat, lon) = coords.ok_or_else(|| NEED_CITY.to_string())?;
                let (st, body) = http::get(weather::HOST, &weather::forecast_path(lat, lon), UA).map_err(|_| "sem internet".to_string())?;
                if st != 200 {
                    return Err(format!("serviço do clima respondeu {st}"));
                }
                let w = weather::parse(&String::from_utf8_lossy(&body)).ok_or("resposta do clima inválida")?;
                Ok((w, place, found))
            })();
            {
                let mut s = shared.lock().unwrap();
                match result {
                    Ok((w, p, f)) => {
                        log::info!("clima: {:.0}° ({})", w.temp, weather::describe(w.code));
                        s.weather = Some(w);
                        s.place = p;
                        s.weather_err = None;
                        s.need_city = false;
                        if f.is_some() {
                            s.found = f;
                        }
                    }
                    Err(e) => {
                        log::info!("clima: {e}");
                        s.need_city = e == NEED_CITY;
                        s.weather_err = Some(e);
                    }
                }
            }
            busy.store(false, SeqCst);
            unsafe {
                let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PROD, WPARAM(0), LPARAM(0));
            }
        });
    }

    pub fn refresh_agenda(&mut self, settings: &Settings) {
        self.refresh_system_calendar(settings.get_bool("agenda_windows", true));
        let urls: Vec<String> = settings.get("agenda_ics").unwrap_or("").split_whitespace().map(str::to_string).collect();
        self.agenda_at = Some(Instant::now());
        if urls.is_empty() {
            let mut s = self.shared.lock().unwrap();
            s.agenda = Calendar::default();
            s.agenda_ok = false;
            s.agenda_err = None;
            return;
        }
        if self.busy_agenda.swap(true, SeqCst) {
            return;
        }
        let (shared, busy, notify) = (self.shared.clone(), self.busy_agenda.clone(), self.notify);
        std::thread::spawn(move || {
            let mut cal = Calendar::default();
            let mut err = None;
            for u in &urls {
                let Some((host, path)) = http::split_url(u) else {
                    err = Some("o link precisa começar com https:// ou webcal://".to_string());
                    continue;
                };
                match http::get_max(&host, &path, UA, 8 * 1024 * 1024) {
                    Ok((200, body)) => {
                        let mut c = Calendar::parse(&String::from_utf8_lossy(&body));
                        c.prune(now_min());
                        cal.merge(c);
                    }
                    Ok((st, _)) => err = Some(format!("a agenda respondeu {st} (o link é o “endereço secreto em formato iCal”?)")),
                    Err(_) => err = Some("sem internet".into()),
                }
            }
            log::info!("agenda: {} eventos guardados{}", cal.len(), err.as_deref().map(|e| format!(" ({e})")).unwrap_or_default());
            {
                let mut s = shared.lock().unwrap();
                s.agenda_ok = err.is_none() || !cal.is_empty();
                s.agenda = cal;
                s.agenda_err = err;
            }
            busy.store(false, SeqCst);
            unsafe {
                let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PROD, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// Lê o calendário do Windows numa thread (só quando ligado; sem pacote o Windows nega).
    fn refresh_system_calendar(&mut self, on: bool) {
        if !on {
            self.shared.lock().unwrap().system.clear();
            return;
        }
        if self.busy_system.swap(true, SeqCst) {
            return;
        }
        let (shared, busy, notify) = (self.shared.clone(), self.busy_system.clone(), self.notify);
        std::thread::spawn(move || {
            let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
            let utc = time::to_min(now.wYear as i32, now.wMonth as u32, now.wDay as u32, now.wHour as u32, now.wMinute as u32);
            match crate::wincal::upcoming(utc, 60, &utc_to_local) {
                Some(v) => {
                    log::info!("calendário do Windows: {} eventos", v.len());
                    shared.lock().unwrap().system = v;
                }
                None => {
                    // Uma vez basta: a resposta não muda enquanto o Vitral está aberto.
                    static SAID: AtomicBool = AtomicBool::new(false);
                    if !SAID.swap(true, SeqCst) {
                        log::info!("calendário do Windows: indisponível (fora do pacote MSIX, sem permissão ou serviço de agenda desligado)");
                    }
                }
            }
            busy.store(false, SeqCst);
            unsafe {
                let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PROD, WPARAM(0), LPARAM(0));
            }
        });
    }

    /// Força buscar de novo (mudou a cidade ou o link).
    pub fn reload(&mut self, settings: &Settings) {
        self.weather_at = None;
        self.agenda_at = None;
        self.geo_tried = false;
        self.shared.lock().unwrap().need_city = false;
        if settings.get_bool("clima", true) {
            self.refresh_weather(settings);
        }
        self.refresh_agenda(settings);
    }

    /// Demonstração: como se ninguém tivesse escolhido a cidade.
    pub fn demo_need_city(&mut self) {
        self.weather_at = Some(Instant::now());
        self.busy_weather.store(true, SeqCst);
        let mut s = self.shared.lock().unwrap();
        s.weather = None;
        s.need_city = true;
    }

    /// Dados de exemplo para as demonstrações (não grava nada).
    pub fn demo_data(&mut self) {
        let now = now_min();
        let mut s = Store::default();
        for (t, col) in [("Revisar o contrato", 0), ("Responder os e-mails", 0), ("Montar a apresentação", 1), ("Pagar a conta de luz", 2)] {
            s.add_task(t);
            s.tasks.last_mut().unwrap().col = col;
        }
        s.add_note("Ideias para o fim de semana\nTrilha no sábado de manhã\nComprar carvão");
        s.add_note("Lista do mercado\nCafé, arroz, frutas");
        s.add_reminder("Ligar para o dentista", now + 50);
        s.add_reminder("Tirar a roupa da máquina", now + 15);
        s.add_reminder("Reunião de equipe", now - 120);
        s.reminders.iter_mut().filter(|r| r.at < now).for_each(|r| r.done = true);
        self.store = s;
        self.pomo.start(Instant::now() - Duration::from_secs(7 * 60 + 18));
        let mut sh = self.shared.lock().unwrap();
        let today = now.div_euclid(1440);
        sh.weather = Some(Weather {
            temp: 27.0,
            code: 2,
            is_day: true,
            days: (0..5).map(|k| weather::Day { day: today + k, code: [1, 1, 3, 61, 95][k as usize], max: 29.0 - k as f32, min: 18.0 + k as f32 * 0.5, rain: [None, Some(5), Some(20), Some(70), Some(90)][k as usize] }).collect(),
        });
        sh.place = "Curitiba, Paraná".into();
        let ics = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1\r\nDTSTART:{d}T093000\r\nDTEND:{d}T100000\r\nRRULE:FREQ=DAILY;COUNT=20\r\nSUMMARY:Reunião diária\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:2\r\nDTSTART:{d}T143000\r\nDTEND:{d}T153000\r\nSUMMARY:Dentista\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:3\r\nDTSTART;VALUE=DATE:{d}\r\nSUMMARY:Aniversário da Ana\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            d = {
                let (y, m, d) = time::civil_from_days(today);
                format!("{y:04}{m:02}{d:02}")
            }
        );
        sh.agenda = Calendar::parse(&ics);
        sh.agenda_ok = true;
    }

    /// Eventos entre `from` e `to` (minutos locais).
    pub fn events(&self, from: i64, to: i64) -> Vec<Occurrence> {
        let sh = self.shared.lock().unwrap();
        let mut v = sh.agenda.between(from, to, &utc_to_local);
        v.extend(sh.system.iter().filter(|o| o.end > from && o.start < to).cloned());
        v.sort_by_key(|o| (o.start, !o.all_day));
        v
    }

    /// Lembretes que venceram agora (já marcados como avisados e gravados).
    pub fn due_reminders(&mut self) -> Vec<Reminder> {
        let due = self.store.due(now_min());
        if !due.is_empty() {
            self.store.save();
        }
        due
    }

    /// Quanto falta para o próximo lembrete (para programar o relógio).
    pub fn next_reminder_in(&self) -> Option<Duration> {
        let t = self.store.next_due()?;
        let now = unsafe { GetLocalTime() };
        let now_ms = (now_min() * 60 + now.wSecond as i64) * 1000 + now.wMilliseconds as i64;
        Some(Duration::from_millis((t * 60_000 - now_ms).max(0) as u64))
    }
}

/// Localização do Windows (se o usuário deixou os apps da área de trabalho usarem).
fn geolocate() -> Option<(f64, f64)> {
    use windows::Devices::Geolocation::Geolocator;
    use windows::Foundation::AsyncStatus;
    let g = Geolocator::new().ok()?;
    let op = g.GetGeopositionAsync().ok()?;
    let start = Instant::now();
    while op.Status().ok()? == AsyncStatus::Started {
        if start.elapsed() > Duration::from_secs(10) {
            let _ = op.Cancel();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let p = op.GetResults().ok()?.Coordinate().ok()?.Point().ok()?.Position().ok()?;
    log::info!("clima: usando a localização do Windows");
    Some(((p.Latitude * 100.0).round() / 100.0, (p.Longitude * 100.0).round() / 100.0))
}
