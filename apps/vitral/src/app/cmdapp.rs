//! Vitral Command dentro do app: executa o que foi digitado na busca.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::App;
use super::flowapp::{set_brightness, set_windows_theme};
use crate::command::Cmd;
use crate::island::Popup;
use vitral_core::i18n::tr;

/// Traduzir: lê o que o Ctrl+C copiou.
pub(super) const TIMER_CMD_TRANSLATE: usize = 43;
/// Suspender daqui a N minutos.
pub(super) const TIMER_CMD_SLEEP: usize = 44;
/// Fim do "manter acordado por N minutos".
pub(super) const TIMER_CMD_AWAKE: usize = 45;
/// Converter: espera o Explorer voltar para a frente.
pub(super) const TIMER_CMD_CONVERT: usize = 46;
/// Recorte da tela atrasado.
pub(super) const TIMER_CMD_SNIP: usize = 47;
/// Espera o OCR terminar (roda numa thread de trabalho).
pub(super) const TIMER_CMD_OCR: usize = 48;
/// IA no texto: lê o que o Ctrl+C copiou.
pub(super) const TIMER_CMD_AI: usize = 54;

fn clip_seq() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// Monitores da esquerda para a direita (e de cima para baixo), como a pessoa vê.
fn ordered_monitors() -> Vec<RECT> {
    let mut v: Vec<RECT> = crate::sys::monitors().into_iter().map(|h| crate::sys::monitor_info(h).rcWork).collect();
    v.sort_by_key(|r| (r.left, r.top));
    v
}

fn usable(h: HWND) -> bool {
    !h.is_invalid() && unsafe { IsWindow(Some(h)).as_bool() }
}

impl App {
    /// Abre (e cria, na primeira vez) a pasta temporária da área de trabalho.
    pub(super) fn desk_temp(&mut self) {
        let mut dir = self.settings.get("pasta_temporaria").unwrap_or_default().to_string();
        if dir.is_empty() || !std::path::Path::new(&dir).is_dir() {
            let name = format!("{} (VitralNT)", tr("Temporário"));
            match crate::deskgroups::ensure_temp(&name) {
                Some(p) => {
                    dir = p.to_string_lossy().into_owned();
                    self.settings.set("pasta_temporaria", &dir);
                    self.save_settings();
                }
                None => {
                    self.cmd_popup(tr("Não deu para criar a pasta").into_owned(), String::new());
                    return;
                }
            }
        }
        crate::apps::launch(&dir);
        let days = self.settings.get("temporaria_dias").and_then(|d| d.parse().ok()).unwrap_or(7u64);
        self.cmd_popup(tr("Área temporária").into_owned(), format!("{} {days} {}", tr("O que ficar lá mais de"), tr("dias vai para a Lixeira")));
    }

    /// Liga ou desliga "arquivo novo vai para o grupo do tipo dele".
    pub(super) fn desk_rules_toggle(&mut self) {
        let on = !self.settings.get_bool("regras_novos_arquivos", false);
        self.settings.set_bool("regras_novos_arquivos", on);
        self.save_settings();
        self.apply_window_keys();
        let (a, b) = if on {
            (tr("Regras ligadas"), tr("Arquivos novos na área de trabalho vão para o grupo do tipo deles"))
        } else {
            (tr("Regras desligadas"), tr("Arquivos novos ficam onde o Windows puser"))
        };
        self.cmd_popup(a.into_owned(), b.into_owned());
        self.sync_preferences();
    }
    /// Abre o recorte do Windows; a imagem cai no histórico da busca.
    fn start_snip(&mut self) {
        if let Some(d) = &mut self.search {
            d.snip_at = Some(Instant::now());
        }
        crate::apps::launch("ms-screenclip:");
    }

    pub(super) fn cmd_popup(&mut self, title: String, text: String) {
        self.flow_popup(title, text, None);
    }

    /// Executa um comando da busca. `prev`: a janela que estava na frente.
    pub(super) fn run_command(&mut self, cmd: Cmd, prev: HWND) {
        log::info!("comando: {cmd:?}");
        match cmd {
            Cmd::Brightness(p) => {
                set_brightness(p);
                self.island.show_popup(Popup::Brightness { level: p as f32 / 100.0 }, Instant::now());
                self.raise();
                self.set_visible_state();
                self.dirty = true;
            }
            Cmd::BrightnessOn(m, p) => {
                if let Some(h) = crate::sys::monitors().get(m - 1).copied() {
                    let hm = h.0 as isize;
                    // Monitores externos pelo DDC/CI; se não responder, é a tela do notebook.
                    std::thread::spawn(move || {
                        let h = windows::Win32::Graphics::Gdi::HMONITOR(hm as *mut _);
                        if !vitral_system::brightness::ddc_set(h, p as u32) {
                            let _ = vitral_system::brightness::set_internal(p as u32);
                        }
                    });
                    self.island.show_popup(Popup::Brightness { level: p as f32 / 100.0 }, Instant::now());
                    self.raise();
                    self.set_visible_state();
                    self.dirty = true;
                } else {
                    self.cmd_popup(format!("{} {m}?", tr("Monitor")), String::new());
                }
            }
            Cmd::Volume(p) => {
                if let Some(v) = &self.volume {
                    v.set_mute(false);
                    v.set(p as f32 / 100.0);
                }
            }
            Cmd::Mute => {
                if let Some(v) = &self.volume {
                    let muted = v.get().is_some_and(|(_, m)| m);
                    v.set_mute(!muted);
                }
            }
            Cmd::Timer(m) => self.start_timer(m),
            Cmd::Focus(m) => self.start_focus(m),
            Cmd::Theme { light } => {
                set_windows_theme(light);
                self.cmd_popup(tr(if light { "Tema claro" } else { "Tema escuro" }).into_owned(), tr("Windows e apps").into_owned());
            }
            Cmd::Convert => {
                // A busca fechou agora: devolve a frente ao Explorer e lê a seleção logo depois.
                if usable(prev) {
                    unsafe {
                        let _ = SetForegroundWindow(prev);
                    }
                }
                self.cmd_convert_from = Some(prev);
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_CMD_CONVERT, 150, None);
                }
            }
            Cmd::Monitor(k) => self.send_window_to_monitor(prev, k),
            Cmd::Translate => {
                if !usable(prev) {
                    return;
                }
                let before = clip_seq();
                unsafe {
                    let _ = SetForegroundWindow(prev);
                }
                crate::launcher::send_copy();
                self.cmd_translate = Some(before);
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_CMD_TRANSLATE, 350, None);
                }
            }
            Cmd::AiText(k) => self.ai_text_begin(prev, k),
            Cmd::OnTop => {
                if !usable(prev) {
                    return;
                }
                unsafe {
                    let ex = GetWindowLongPtrW(prev, GWL_EXSTYLE) as u32;
                    let on = ex & WS_EX_TOPMOST.0 == 0;
                    let _ = SetWindowPos(prev, Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
                    let _ = SetForegroundWindow(prev);
                    let title = tr(if on { "Sempre no topo: ligado" } else { "Sempre no topo: desligado" }).into_owned();
                    self.cmd_popup(title, window_title(prev));
                }
            }
            Cmd::Opacity(p) => {
                if !usable(prev) {
                    return;
                }
                unsafe {
                    let ex = GetWindowLongPtrW(prev, GWL_EXSTYLE);
                    if p >= 100 {
                        let _ = SetLayeredWindowAttributes(prev, COLORREF(0), 255, LWA_ALPHA);
                        if self.cmd_layered.contains(&(prev.0 as isize)) {
                            SetWindowLongPtrW(prev, GWL_EXSTYLE, ex & !(WS_EX_LAYERED.0 as isize));
                            self.cmd_layered.retain(|h| *h != prev.0 as isize);
                        }
                    } else {
                        if ex & WS_EX_LAYERED.0 as isize == 0 {
                            SetWindowLongPtrW(prev, GWL_EXSTYLE, ex | WS_EX_LAYERED.0 as isize);
                            self.cmd_layered.push(prev.0 as isize);
                        }
                        let alpha = (p as u32 * 255 / 100) as u8;
                        if SetLayeredWindowAttributes(prev, COLORREF(0), alpha, LWA_ALPHA).is_err() {
                            self.cmd_popup(tr("Essa janela não aceita transparência").into_owned(), window_title(prev));
                            return;
                        }
                    }
                    let _ = SetForegroundWindow(prev);
                }
            }
            Cmd::Awake(m) => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_CMD_AWAKE);
                }
                self.cmd_awake = match m {
                    0 => None,
                    u32::MAX => Some(None),
                    m => {
                        unsafe {
                            let _ = SetTimer(Some(self.hwnd), TIMER_CMD_AWAKE, m.saturating_mul(60_000), None);
                        }
                        Some(Some(Instant::now() + Duration::from_secs(m as u64 * 60)))
                    }
                };
                self.apply_execution_state();
                let (title, text) = match m {
                    0 => (tr("O PC pode dormir de novo").into_owned(), String::new()),
                    u32::MAX => (tr("PC acordado").into_owned(), tr("Até você digitar \"acordado off\"").into_owned()),
                    m => (tr("PC acordado").into_owned(), format!("{m} min")),
                };
                self.cmd_popup(title, text);
            }
            Cmd::PowerIn { minutes, sleep } => {
                self.cancel_power();
                if sleep {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_CMD_SLEEP, minutes.saturating_mul(60_000), None);
                    }
                    self.cmd_power = Some(true);
                } else {
                    let _ = std::os::windows::process::CommandExt::creation_flags(&mut std::process::Command::new("shutdown.exe"), 0x0800_0000).args(["/s", "/t", &(minutes * 60).to_string()]).spawn();
                    self.cmd_power = Some(false);
                }
                let title = if sleep { tr("Suspender em") } else { tr("Desligar em") };
                self.cmd_popup(format!("{title} {minutes} min"), tr("Digite \"desligar cancelar\" para desistir").into_owned());
            }
            Cmd::CancelPower => {
                self.cancel_power();
                self.cmd_popup(tr("Desligamento cancelado").into_owned(), String::new());
            }
            Cmd::CopyPaths => {
                if usable(prev) {
                    unsafe {
                        let _ = SetForegroundWindow(prev);
                    }
                }
                match crate::selection::of_window(prev) {
                    Some(p) => {
                        let text: Vec<String> = p.files.iter().map(|f| f.display().to_string()).collect();
                        crate::textedit::copy(self.hwnd, &text.join("\r\n"));
                        self.cmd_popup(format!("{} {}", text.len(), tr("caminho(s) copiado(s)")), text.first().cloned().unwrap_or_default());
                    }
                    None => self.cmd_popup(tr("Nenhum arquivo selecionado").into_owned(), tr("Selecione no Explorer antes de abrir a busca").into_owned()),
                }
            }
            Cmd::Private(m) => {
                if m == 0 {
                    self.clip_private = None;
                    self.cmd_popup(tr("Modo privado desligado").into_owned(), tr("O histórico de cópias volta a guardar").into_owned());
                } else {
                    self.clip_private = Some(Instant::now() + Duration::from_secs(m as u64 * 60));
                    self.cmd_popup(tr("Modo privado").into_owned(), format!("{m} min · {}", tr("nada vai para o histórico")));
                }
            }
            Cmd::Snip(s) => {
                if s == 0 {
                    self.start_snip();
                } else {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_CMD_SNIP, s * 1000, None);
                    }
                    self.cmd_popup(tr("Recorte da tela").into_owned(), format!("{} {s} s", tr("começa em")));
                }
            }
            Cmd::Ocr(path) => match path.or_else(|| self.search.as_ref().and_then(|d| d.images.first()).map(|i| i.path.clone())) {
                None => self.cmd_popup(tr("Nenhum print copiado").into_owned(), tr("Faça um recorte (\"print\" na busca) e tente de novo").into_owned()),
                Some(p) => {
                    let (tx, rx) = std::sync::mpsc::channel();
                    std::thread::spawn(move || {
                        let r = vitral_convert::ocr_image(&p).map_err(|e| e.message.to_string());
                        let _ = tx.send(r);
                    });
                    self.cmd_ocr = Some(rx);
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_CMD_OCR, 200, None);
                    }
                }
            },
            Cmd::PinImage(path) => match path.or_else(|| self.search.as_ref().and_then(|d| d.images.first()).map(|i| i.path.clone())) {
                Some(p) if crate::pinwin::show(&p) => {}
                _ => self.cmd_popup(tr("Nenhum print copiado").into_owned(), tr("Faça um recorte (\"print\" na busca) e tente de novo").into_owned()),
            },
            Cmd::Open(p) => crate::apps::launch(&p.to_string_lossy()),
            Cmd::Record(gif) => {
                let kind = if gif { crate::recorder::Kind::Gif } else { crate::recorder::Kind::Mp4 };
                if !crate::recorder::start(self.hwnd, kind) {
                    self.cmd_popup(tr("Já tem uma gravação").into_owned(), tr("Digite \"parar gravação\" na busca ou clique em Parar").into_owned());
                }
            }
            Cmd::Shot => {
                crate::recorder::start(self.hwnd, crate::recorder::Kind::Shot);
            }
            Cmd::RecordStop => {
                if !crate::recorder::stop() {
                    self.cmd_popup(tr("Nenhuma gravação em andamento").into_owned(), String::new());
                }
            }
            Cmd::Annotate(path) => match path.or_else(|| self.search.as_ref().and_then(|d| d.images.first()).map(|i| i.path.clone())) {
                Some(p) if crate::annotate::open(&p) => {}
                _ => self.cmd_popup(tr("Nenhum print copiado").into_owned(), tr("Faça um recorte (\"print\" na busca) e tente de novo").into_owned()),
            },
            Cmd::Sticky(text) => crate::stickies::create(&text),
            Cmd::PhoneSend(text) => match &self.phone {
                Some(p) => {
                    p.send_text(&text);
                    self.cmd_popup(tr("Enviado ao celular").into_owned(), tr("Aparece na aba Texto da página do celular").into_owned());
                }
                None => self.cmd_popup(tr("O celular está desligado").into_owned(), tr("Ligue em Configurações › Celular").into_owned()),
            },
            Cmd::Ruler => crate::ruler::toggle(),
            Cmd::WallLive => self.pick_wallpaper(),
            Cmd::Explorer => self.open_explorer(None),
            Cmd::Overview => self.toggle_overview(),
            Cmd::Reading => {
                if usable(prev) {
                    unsafe {
                        let _ = SetForegroundWindow(prev);
                    }
                }
                let alpha = self.settings.get("leitura_escuro").and_then(|v| v.parse().ok()).unwrap_or(170u8);
                let on = crate::reading::toggle(alpha);
                self.cmd_popup(if on { tr("Modo leitura ligado") } else { tr("Modo leitura desligado") }.into_owned(), tr("\"modo leitura\" de novo desliga").into_owned());
            }
            Cmd::Expansions => {
                crate::expander::load();
                crate::apps::launch(&format!("notepad.exe \"{}\"", crate::expander::file().display()));
            }
            Cmd::FavToggle => match crate::selection::folder_of(prev) {
                Some(dir) => {
                    let on = crate::filetools::toggle_favorite(&dir);
                    let title = if on { tr("Pasta favoritada") } else { tr("Pasta tirada dos favoritos") };
                    self.cmd_popup(title.into_owned(), format!("{} · {}", dir.display(), tr("digite \"fav\" na busca")));
                }
                None => self.cmd_popup(tr("Abra a pasta no Explorer antes").into_owned(), tr("Depois abra a busca e digite \"favoritar\"").into_owned()),
            },
            Cmd::Rename(pattern) => match crate::selection::of_window(prev) {
                Some(p) => match crate::filetools::rename(&p.files, &pattern) {
                    Ok(n) => self.cmd_popup(format!("{n} {}", tr("arquivo(s) renomeado(s)")), tr("\"renomear desfazer\" volta os nomes").into_owned()),
                    Err(e) => self.cmd_popup(tr("Não deu para renomear").into_owned(), tr(e).into_owned()),
                },
                None => self.cmd_popup(tr("Selecione os arquivos no Explorer antes").into_owned(), String::new()),
            },
            Cmd::RenameUndo => {
                let n = crate::filetools::undo_rename();
                self.cmd_popup(format!("{n} {}", tr("arquivo(s) com o nome de volta")), String::new());
            }
            Cmd::Duplicates | Cmd::Storage => {
                // A pasta selecionada, a aberta no Explorer, ou a pasta pessoal.
                let dir = crate::selection::of_window(prev)
                    .and_then(|p| p.files.into_iter().find(|f| f.is_dir()))
                    .or_else(|| crate::selection::folder_of(prev))
                    .or_else(|| std::env::var_os("USERPROFILE").map(std::path::PathBuf::from));
                if let Some(dir) = dir {
                    self.cmd_popup(tr("Procurando… aviso quando terminar").into_owned(), dir.display().to_string());
                    if matches!(cmd, Cmd::Duplicates) {
                        crate::filetools::start_duplicates(self.hwnd, dir);
                    } else {
                        crate::filetools::start_storage(self.hwnd, dir);
                    }
                }
            }
            Cmd::NetStatus => {
                let (level, metered) = crate::netmon::status();
                let extra = if metered { tr("Conexão tarifada (dados móveis)").into_owned() } else { String::new() };
                self.cmd_popup(tr(crate::netmon::describe(level)).into_owned(), extra);
            }
            Cmd::Eyedropper => crate::eyedropper::start(self.hwnd),
            Cmd::Magnifier => {
                crate::apps::launch("magnify.exe");
            }            Cmd::VitralTheme(key) => {
                log::info!("tema: {key}");
                self.settings.set("tema", &key);
                self.save_settings();
                crate::appearance::refresh_look(&self.settings);
                self.redraw_everything();
            }
            Cmd::WallOn(m) => {
                if let Some(path) = crate::wallpapers::choose_image(self.hwnd, "Imagem para este monitor") {
                    match crate::wallpapers::set_on_monitor(m, &path) {
                        Ok(()) => {
                            log::info!("papel de parede: monitor {m} trocado");
                            if let Some(d) = &self.desktop {
                                d.rebuild();
                            }
                        }
                        Err(e) => self.cmd_popup(tr("Papel de parede").into_owned(), tr(e).into_owned()),
                    }
                }
            }
            Cmd::WallSpan => {
                if let Some(path) = crate::wallpapers::choose_image(self.hwnd, "Imagem panorâmica") {
                    match crate::wallpapers::set_span(&path) {
                        Ok(()) => {
                            log::info!("papel de parede: panorâmico");
                            if let Some(d) = &self.desktop {
                                d.rebuild();
                            }
                        }
                        Err(e) => self.cmd_popup(tr("Papel de parede").into_owned(), tr(e).into_owned()),
                    }
                }
            }
            Cmd::DeskOrganize => match crate::deskicons::organize() {
                Ok((n, groups)) => {
                    log::info!("área de trabalho: {n} ícone(s) organizados em {} grupo(s)", groups.len());
                    let groups: Vec<crate::fences::Group> = groups.into_iter().map(|(rect, t)| crate::fences::Group { rect, title: t.to_string() }).collect();
                    crate::fences::save(&groups);
                    if self.settings.get_bool("grupos_vidro", true) {
                        crate::fences::show(&groups, !crate::appearance::light());
                    }
                    self.cmd_popup(tr("Ícones organizados por tipo").into_owned(), format!("{n} · {}", tr("\"voltar ícones\" desfaz")));
                }
                Err(e) => self.cmd_popup(tr("Não deu para organizar").into_owned(), tr(e).into_owned()),
            },
            Cmd::DeskSave => {
                let n = crate::deskicons::save_layout();
                self.cmd_popup(tr("Arranjo dos ícones guardado").into_owned(), format!("{n} · {}", tr("para estes monitores")));
            }
            Cmd::DeskRestore => match crate::deskicons::restore_layout() {
                Some(n) => {
                    crate::fences::save(&[]);
                    crate::fences::hide();
                    self.cmd_popup(tr("Arranjo dos ícones de volta").into_owned(), format!("{n}"))
                }
                None => self.cmd_popup(tr("Nenhum arranjo guardado para estes monitores").into_owned(), tr("Digite \"guardar ícones\" primeiro").into_owned()),
            },
            Cmd::DeskIcons(show) => {
                let show = show.unwrap_or(!crate::deskicons::icons_visible());
                if show && self.settings.get_bool("grupos_vidro", true) {
                    crate::fences::show(&crate::fences::load(), !crate::appearance::light());
                } else if !show {
                    crate::fences::hide();
                }
                if !crate::deskicons::set_icons_visible(show) {
                    self.cmd_popup(tr("Não achei os ícones da área de trabalho.").into_owned(), String::new());
                }
            }
            Cmd::DeskEditGroups => {
                if !crate::deskgroups::edit_groups() {
                    self.cmd_popup(tr("Ainda não há grupos").into_owned(), tr("Organize antes: \"organizar área de trabalho\" na busca").into_owned());
                }
            }
            Cmd::DeskTemp => self.desk_temp(),
            Cmd::DeskRules => self.desk_rules_toggle(),
            Cmd::VGroupNew(title) => {
                let title = if title.is_empty() { tr("Grupo").into_owned() } else { title };
                crate::vgroups::create(&title);
                self.cmd_popup(tr("Grupo virtual criado").into_owned(), tr("Arraste arquivos, pastas ou programas para dentro").into_owned());
            }
            Cmd::Qr(text) => {
                if !crate::qrwin::show(self.hwnd, &text) {
                    self.cmd_popup(tr("Texto grande demais para um QR Code").into_owned(), String::new());
                }
            }
        }
    }

    fn cancel_power(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_CMD_SLEEP);
        }
        if self.cmd_power == Some(false) {
            let _ = std::os::windows::process::CommandExt::creation_flags(&mut std::process::Command::new("shutdown.exe"), 0x0800_0000).arg("/a").spawn();
        }
        self.cmd_power = None;
    }

    /// Foco de N minutos: Pomodoro (com a barra superior) ou o temporizador da ilha.
    fn start_focus(&mut self, minutes: u32) {
        if let Some(p) = &mut self.prod {
            use vitral_productivity::pomodoro::Phase;
            let saved = p.pomo.cfg.focus;
            p.pomo.stop();
            p.pomo.phase = Phase::Focus;
            p.pomo.cfg.focus = minutes;
            p.pomo.start(Instant::now());
            // O tempo de foco escolhido vale só desta vez.
            p.pomo.cfg.focus = saved;
            self.sync_pomodoro();
        } else {
            self.start_timer(minutes);
            self.island.timer_label = "Foco restante";
        }
    }

    /// Manda a janela para o monitor `k` (1 = o mais à esquerda), no mesmo lugar relativo.
    fn send_window_to_monitor(&mut self, h: HWND, k: usize) {
        let mons = ordered_monitors();
        let Some(to) = mons.get(k - 1).copied() else {
            self.cmd_popup(format!("{} {k}", tr("Não existe o monitor")), format!("{} {}", mons.len(), tr("monitor(es) conectados")));
            return;
        };
        if !usable(h) {
            return;
        }
        unsafe {
            let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut wp).is_err() {
                return;
            }
            let max = wp.showCmd == SW_SHOWMAXIMIZED.0 as u32 || IsZoomed(h).as_bool();
            let from = crate::sys::monitor_info(windows::Win32::Graphics::Gdi::MonitorFromWindow(h, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST)).rcWork;
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            let (fw, fh) = ((from.right - from.left).max(1) as f32, (from.bottom - from.top).max(1) as f32);
            let (tw, th) = ((to.right - to.left) as f32, (to.bottom - to.top) as f32);
            let w = ((r.right - r.left) as f32).min(tw) as i32;
            let hgt = ((r.bottom - r.top) as f32).min(th) as i32;
            let x = to.left + (((r.left - from.left) as f32 / fw) * tw) as i32;
            let y = to.top + (((r.top - from.top) as f32 / fh) * th) as i32;
            let x = x.clamp(to.left, to.right - w);
            let y = y.clamp(to.top, to.bottom - hgt);
            if max {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetWindowPos(h, None, x, y, w, hgt, SWP_NOZORDER | SWP_NOACTIVATE);
            if max {
                let _ = ShowWindow(h, SW_MAXIMIZE);
            }
            let _ = SetForegroundWindow(h);
        }
    }

    /// Agentes trabalhando ou "acordado": o PC não dorme (com "acordado", a tela também não apaga).
    pub(super) fn apply_execution_state(&mut self) {
        use windows::Win32::System::Power::{ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
        let mut f = ES_CONTINUOUS;
        if self.keep_awake {
            f |= ES_SYSTEM_REQUIRED;
        }
        if self.cmd_awake.is_some() {
            f |= ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED;
        }
        unsafe {
            SetThreadExecutionState(f);
        }
    }

    /// IA no texto selecionado: copia a seleção da janela `prev` e, com o texto em mãos, pede a ação
    /// (ou mostra o menu, se `action` for `usize::MAX`).
    pub(super) fn ai_text_begin(&mut self, prev: HWND, action: usize) {
        if !usable(prev) {
            self.cmd_popup(tr("Selecione um texto antes").into_owned(), tr("Depois aperte Ctrl+Alt+A").into_owned());
            return;
        }
        let before = clip_seq();
        unsafe {
            let _ = SetForegroundWindow(prev);
        }
        crate::launcher::send_copy();
        self.cmd_ai = Some((before, prev, action));
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_CMD_AI, 350, None);
        }
    }

    /// A IA respondeu: mostra a janela com o resultado.
    pub(super) fn ai_text_done(&mut self) {
        let Some((action, r)) = crate::aitext::take() else { return };
        match r {
            Ok(text) => {
                self.island.show_popup(Popup::Agent { name: "IA".into(), working: false, text: tr("Pronto").into_owned() }, Instant::now());
                crate::aitext::show(self.hwnd, self.ai_source, action, &text);
            }
            Err(e) => {
                self.island.show_popup(Popup::Agent { name: "IA".into(), working: false, text: tr(&e).into_owned() }, Instant::now());
            }
        }
        self.dirty = true;
    }

    pub(super) fn cmd_timer(&mut self, id: usize) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), id);
        }
        match id {
            TIMER_CMD_TRANSLATE => {
                let Some(before) = self.cmd_translate.take() else { return };
                let text = if clip_seq() != before { crate::launcher::read_clipboard_text(self.hwnd).unwrap_or_default() } else { String::new() };
                let text: String = text.trim().chars().take(4000).collect();
                if text.is_empty() {
                    self.cmd_popup(tr("Selecione um texto antes").into_owned(), tr("Depois digite \"traduzir\" na busca").into_owned());
                    return;
                }
                let lang = vitral_core::i18n::current().code().split('-').next().unwrap_or("en").to_string();
                let url = format!("https://translate.google.com/?sl=auto&tl={lang}&op=translate&text={}", vitral_core::http::encode(&text));
                crate::apps::launch(&url);
            }
            TIMER_CMD_AI => {
                let Some((before, source, action)) = self.cmd_ai.take() else { return };
                let text = if clip_seq() != before { crate::launcher::read_clipboard_text(self.hwnd).unwrap_or_default() } else { String::new() };
                let text: String = text.trim().chars().take(6000).collect();
                if text.is_empty() {
                    self.cmd_popup(tr("Selecione um texto antes").into_owned(), tr("Depois aperte Ctrl+Alt+A").into_owned());
                    return;
                }
                let action = if action == usize::MAX {
                    match crate::aitext::choose(self.hwnd) {
                        Some(a) => a,
                        None => return,
                    }
                } else {
                    action
                };
                self.ai_source = source;
                crate::aitext::start(action, text, self.hwnd);
                let doing = tr(crate::aitext::ACTIONS[action].1).into_owned();
                self.island.show_popup(Popup::Agent { name: "IA".into(), working: true, text: doing }, Instant::now());
                self.dirty = true;
            }
            TIMER_CMD_SLEEP => {
                self.cmd_power = None;
                log::info!("comando: suspendendo o PC");
                unsafe {
                    let _ = windows::Win32::System::Power::SetSuspendState(0, 0, 0);
                }
            }
            TIMER_CMD_AWAKE => {
                self.cmd_awake = None;
                self.apply_execution_state();
            }
            TIMER_CMD_SNIP => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_CMD_SNIP);
                }
                self.start_snip();
            }
            TIMER_CMD_OCR => {
                let got = match &self.cmd_ocr {
                    Some(rx) => match rx.try_recv() {
                        Ok(r) => Some(r),
                        Err(std::sync::mpsc::TryRecvError::Empty) => return,
                        Err(_) => Some(Err(tr("O leitor de texto parou").into_owned())),
                    },
                    None => None,
                };
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_CMD_OCR);
                }
                self.cmd_ocr = None;
                match got {
                    Some(Ok(text)) if !text.trim().is_empty() => {
                        let text = text.trim().replace('\n', "\r\n");
                        crate::textedit::copy(self.hwnd, &text);
                        self.cmd_popup(tr("Texto do print copiado").into_owned(), format!("{} {}", text.chars().count(), tr("caracteres · Ctrl+V cola")));
                    }
                    Some(Ok(_)) => self.cmd_popup(tr("Não achei texto no print").into_owned(), String::new()),
                    Some(Err(e)) => self.cmd_popup(tr("Não deu para ler o texto").into_owned(), tr(&e).into_owned()),
                    None => {}
                }
            }
            TIMER_CMD_CONVERT => {
                let prev = self.cmd_convert_from.take().unwrap_or_default();
                match crate::selection::of_window(prev).or_else(crate::selection::foreground) {
                    Some(p) => self.open_converter(p.files, p.at, false, false),
                    None => self.cmd_popup(tr("Nenhum arquivo selecionado").into_owned(), tr("Selecione no Explorer e digite \"converter\"").into_owned()),
                }
            }
            _ => {}
        }
    }
}

/// Programas de senha: nunca entram no histórico (além dos que você ignorar).
pub(super) const ALWAYS_IGNORED: &[&str] = &["keepass.exe", "keepassxc.exe", "1password.exe", "bitwarden.exe", "lastpass.exe", "dashlane.exe", "enpass.exe", "keeper.exe", "proton pass.exe", "nordpass.exe"];

/// Nome do .exe (minúsculas) de quem pôs o texto na área de transferência agora.
pub(super) fn clipboard_app() -> String {
    unsafe {
        let Ok(owner) = windows::Win32::System::DataExchange::GetClipboardOwner() else { return String::new() };
        let mut pid = 0u32;
        GetWindowThreadProcessId(owner, Some(&mut pid));
        if pid == 0 {
            return String::new();
        }
        crate::apps::process_exe(pid)
            .map(|e| e.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase())
            .unwrap_or_default()
    }
}

impl App {
    /// Programas cujas cópias não vão para o histórico.
    pub(super) fn clip_ignored(&self) -> Vec<String> {
        let mut v: Vec<String> = ALWAYS_IGNORED.iter().map(|s| s.to_string()).collect();
        v.extend(self.settings.get("historico_ignorar").unwrap_or("").split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()));
        v
    }

    pub(super) fn clip_ignore(&mut self, app: &str) {
        let mut list: Vec<String> = self.settings.get("historico_ignorar").unwrap_or("").split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
        if !list.iter().any(|x| x == app) {
            list.push(app.to_string());
            self.settings.set("historico_ignorar", &list.join(","));
            self.save_settings();
            log::info!("histórico: ignorando as cópias de {app}");
        }
    }
}

fn window_title(h: HWND) -> String {
    let mut buf = [0u16; 120];
    let n = unsafe { GetWindowTextW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}
