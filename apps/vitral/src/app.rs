//! Janela da ilha dinâmica: vidro, animação, mouse, menu e atalhos.
//!
//! A janela tem tamanho fixo (a maior forma da ilha) e fica no topo do monitor,
//! sem reservar espaço na tela e sem roubar o foco. A região da janela
//! acompanha a forma da ilha, então os cliques fora dela passam para as janelas de baixo.

use std::path::{Path, PathBuf};
use crate::autostart;
use crate::watchdog;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::Common::{D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, ID2D1Bitmap1, ID2D1SolidColorBrush};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR};
use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, SetWindowRgn, ValidateRect};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{GetSystemPowerStatus, POWERBROADCAST_SETTING, RegisterPowerSettingNotification, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING, GUID_POWER_SAVING_STATUS, GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS};
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObjectEx};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};

use vitral_core::process_stats;
use vitral_glass::capture::{BackendKind, Capture};
use vitral_glass::{GlassParams, GlassRenderer, Quality, ShapeRect, WM_APP_CAPTURE};
use vitral_media::{Artwork, Command, Media, MediaInfo, WM_APP_MEDIA};
use vitral_core::settings::Settings;
use vitral_lyrics::{Lyrics, Track, WM_APP_LYRICS};
use vitral_render::{Gpu, Surface};
use vitral_system::privacy::PrivacyWatcher;
use vitral_system::volume::VolumeWatcher;
use vitral_system::{WM_APP_AUDIO_DEVICE, WM_APP_PRIVACY, WM_APP_VOLUME};

use crate::dock::{self, Dock};
use crate::topbar::{self, TopBar};
use crate::tray::{self as traymod, Tray};
use vitral_system::network::NetworkWatcher;
use vitral_system::WM_APP_NETWORK;
use crate::draw;
use crate::island::{self, Island, Kind, Popup};
use crate::options::Options;
use crate::sys;
use crate::text::Fonts;

mod cmdapp;
mod prefundo;
mod flowapp;
mod explorerapp;
mod extrasapp;
use flowapp::Payload;

pub const CLASS_NAME: PCWSTR = w!("VitralNTIsland");

const TIMER_FULLSCREEN: usize = 1;
/// Transição da luz noturna (liga/desliga aos poucos).
const TIMER_NIGHT: usize = 53;
/// O assistente fixo some com o Explorer: reabre depois.
const TIMER_ASSIST_REOPEN: usize = 55;
/// Alt segurado por um instante: mostrar os números no dock.
const TIMER_ALT_NUMBERS: usize = 57;
/// Troca animada entre claro e escuro (um quadro a cada 16 ms enquanto dura).
const TIMER_THEME_FADE: usize = 61;
/// Pulso do ícone do player no dock (a cada 33 ms enquanto a música toca).
const TIMER_MUSIC_PULSE: usize = 62;
/// Boas-vindas do primeiro uso (um instante depois de abrir).
const TIMER_WELCOME: usize = 63;
const TIMER_CLOCK: usize = 2;
const TIMER_QUIT: usize = 3;
/// Confere se alguma janela encosta no dock (modo "ocultar quando encostar").
const TIMER_DOCK: usize = 4;
/// Depois de 30 s aberto sem cair, a abertura conta como bem-sucedida.
const TIMER_STARTED_OK: usize = 5;
/// Barra superior: CPU/memória, áreas de trabalho, ícones da bandeja.
const TIMER_BAR: usize = 6;
/// Próximo lembrete.
const TIMER_PROD: usize = 7;

const HK_TOGGLE: i32 = 1;
const HK_QUIT: i32 = 2;
const HK_SEARCH: i32 = 3;
/// Win+Alt+teclas para organizar janelas (10, 11, ...).
const HK_TILE: i32 = 10;
/// Win+Alt+F1..F9: ir para a área de trabalho 1..9.
const HK_DESK: i32 = 40;
/// Tecla do microfone (mudo/ligado).
const HK_MIC: i32 = 4;

/// Teclas possíveis para o microfone: (modificadores, tecla virtual, nome no menu e na config).
pub const MIC_KEYS: [(windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS, u32, &str); 3] = [
    (windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0), 'M' as u32, "Ctrl+Alt+Shift+M"),
    (windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(0), 0x13, "Pause"),
    (windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(0), 0x91, "Scroll Lock"),
];

/// Atalhos possíveis da busca rápida (todos com Espaço), na ordem de preferência.
pub const SEARCH_KEYS: [(windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS, &str); 4] = [
    (MOD_ALT, "Alt+Espaço"),
    (windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_SHIFT.0), "Alt+Shift+Espaço"),
    (windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), "Ctrl+Alt+Espaço"),
    (windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_SHIFT.0), "Ctrl+Shift+Espaço"),
];
/// Cola na janela de antes, logo depois de a busca fechar.
const TIMER_PASTE: usize = 9;
/// Janelas novas esperando a regra de posição (um instante depois de aparecerem).
const TIMER_RULES: usize = 10;
/// Copiar da bandeja do Explorer os ícones de quem não respondeu ao aviso.
const TIMER_TRAY_IMPORT: usize = 11;
/// Central de saúde: uma amostra de RAM e CPU a cada 5 minutos.
const TIMER_HEALTH: usize = 49;
/// Redesenho do vidro adiado (ver `CAPTURE_MIN_GAP`).
const TIMER_CAPTURE_LATER: usize = 50;
/// Editor visual: (linha, chave, valores, nomes, padrão). Cada clique passa para o próximo valor.
const TWEAK_ROWS: [(crate::preferences::Action, &str, &[f32], &[&str], f32); 9] = [
    (crate::preferences::Action::TweakRefraction, "ajuste_refracao", &[0.0, 0.5, 1.0, 1.5, 2.0], &["Nenhum", "Pouco", "Normal", "Mais", "Máximo"], 1.0),
    (crate::preferences::Action::TweakOpacity, "ajuste_opacidade", &[0.4, 0.7, 1.0, 1.4, 1.8], &["Bem transparente", "Transparente", "Normal", "Mais opaco", "Opaco"], 1.0),
    (crate::preferences::Action::TweakEdge, "ajuste_borda", &[0.0, 0.5, 1.0, 1.5, 2.0], &["Nenhum", "Pouco", "Normal", "Mais", "Máximo"], 1.0),
    (crate::preferences::Action::TweakShine, "ajuste_reflexos", &[0.0, 0.5, 1.0, 1.5, 2.0], &["Nenhum", "Pouco", "Normal", "Mais", "Máximo"], 1.0),
    (crate::preferences::Action::TweakGrain, "ajuste_granulacao", &[0.0, 1.0, 2.0, 3.0], &["Nenhum", "Normal", "Mais", "Máximo"], 1.0),
    (crate::preferences::Action::TweakShadow, "ajuste_sombras", &[0.0, 0.5, 1.0, 1.5, 2.0], &["Nenhum", "Pouco", "Normal", "Mais", "Máximo"], 1.0),
    (crate::preferences::Action::TweakCorners, "ajuste_cantos", &[-6.0, -3.0, 0.0, 3.0, 6.0], &["Retos", "Pouco arredondados", "Normal", "Mais arredondados", "Bem arredondados"], 0.0),
    (crate::preferences::Action::AnimSpeed, "anim_velocidade", &[0.6, 0.8, 1.0, 1.4, 2.0], &["Lenta", "Calma", "Normal", "Rápida", "Muito rápida"], 1.0),
    (crate::preferences::Action::AnimBounce, "anim_amortecimento", &[1.6, 1.0, 0.75, 0.55], &["Sem pulo", "Normal", "Elástica", "Muito elástica"], 1.0),
];

/// Índice do valor guardado (o mais próximo) na lista.
fn tweak_index(settings: &Settings, key: &str, steps: &[f32], def: f32) -> usize {
    let v = settings.get(key).and_then(|v| v.parse::<f32>().ok()).unwrap_or(def);
    steps.iter().enumerate().min_by(|a, b| (a.1 - v).abs().total_cmp(&(b.1 - v).abs())).map_or(0, |(i, _)| i)
}

fn tweak_label(settings: &Settings, key: &str, steps: &[f32], labels: &[&'static str], def: f32) -> &'static str {
    labels[tweak_index(settings, key, steps, def)]
}

/// Depois de um monitor sair ou voltar: devolve o arranjo dos ícones.
const TIMER_DESK_RESTORE: usize = 51;
/// Arquivo novo na área de trabalho: espera o Explorer pôr o ícone antes de mover.
const TIMER_DESK_NEW: usize = 52;
/// Monitores mudando: espera os avisos do Windows sossegarem para arrumar tudo uma vez só.
const TIMER_DISPLAY: usize = 65;
const DISPLAY_SETTLE_MS: u32 = 350;
/// O PC acordou: espera monitores, rede e Explorer voltarem e confere tudo.
const TIMER_RESUME: usize = 66;
const RESUME_MS: u32 = 2500;
/// A placa de vídeo ou a captura não voltaram: tenta de novo.
const TIMER_GFX_RETRY: usize = 67;
const TIMER_CAPTURE_RETRY: usize = 68;
/// Teste de estresse (`--demo estresse-monitores`).
const TIMER_STRESS: usize = 69;
/// Espera entre as tentativas de refazer a parte gráfica e a captura.
const RETRY_SECS: [u32; 6] = [1, 2, 5, 10, 30, 60];
/// Sem placa de vídeo por tantas tentativas: devolve a barra do Windows enquanto isso.
const TASKBAR_AFTER: usize = 3;
/// Reinícios da placa em 10 minutos que bastam para largar o vidro ao vivo por um tempo.
const CALM_AFTER: usize = 3;
const CALM_WINDOW: Duration = Duration::from_secs(600);
/// Intervalo mínimo entre redesenhos causados só pelo fundo mudando atrás do vidro.
const CAPTURE_MIN_GAP: Duration = Duration::from_millis(250);
const TIMER_GAME_OVERLAY: usize = 12;
/// Alguns segundos depois de fechar o navegador: devolve ao Windows a memória que ele deixou solta.
pub(crate) const TIMER_TRIM: usize = 13;
/// Confere de vez em quando se o processo dos balões do Windows ainda é o mesmo.
const TIMER_TOASTS: usize = 14;
/// App do Google: pôr no lugar (logo depois de ele mudar) e procurar o app (a cada 30 s).
const TIMER_GOOGLE: usize = 15;
const TIMER_GOOGLE_SCAN: usize = 16;
const HK_GAME_OVERLAY: i32 = 5;
const HK_BROWSER: i32 = 6;
const HK_PREFERENCES: i32 = 7;
const HK_CONVERT: i32 = 8;
/// IA no texto selecionado (Ctrl+Alt+A).
const HK_AI: i32 = 9;
/// Assistente: o primeiro atalho livre de `assistant::KEYS`.
const HK_ASSIST: i32 = 60;
/// Demonstração do efeito gênio: hora de a janela voltar.
const TIMER_GENIE_BACK: usize = 60;
/// Alt+1 a Alt+9: abrem o 1º ao 9º app do dock.
const HK_DOCK: i32 = 70;
/// Prévia rápida do arquivo selecionado no Explorer (Ctrl+Alt+P).
const HK_QUICKLOOK: i32 = 31;
/// Teclas do player (Espaço, ←, →, ↑, ↓) só enquanto o mouse está na ilha aberta com música.
const HK_MEDIA: i32 = 90;
/// Central de controle da barra (Ctrl+Alt+Shift+C).
const HK_CONTROL: i32 = 33;
/// Ctrl+Alt+J: visão das janelas.
const HK_OVERVIEW: i32 = 35;
/// Timer para dormir (1 s; 200 ms enquanto abaixa o som).
const TIMER_SLEEP: usize = 64;
/// Quanto tempo a troca de capa leva.
const ART_FADE: Duration = Duration::from_millis(450);
/// Os últimos segundos do timer para dormir abaixam o som aos poucos.
const SLEEP_FADE: f32 = 12.0;

/// Quando o timer para dormir pausa a música.
enum SleepMode {
    At(Instant),
    /// No fim da música que está tocando (pelo nome dela).
    EndOfTrack(String),
}

struct SleepTimer {
    mode: SleepMode,
    /// Qual botão: 0 = 15 min, 1 = 30, 2 = 60, 3 = fim da faixa.
    preset: u8,
    /// Abaixando o som: o nível de antes e de quem (programa do player ou None = PC todo).
    fade: Option<(f32, Option<String>)>,
}

/// Este programa (caminho do executável, minúsculo) é o player `id` (AUMID ou nome do exe)?
fn audio_matches(path: &str, id: &str) -> bool {
    let id = id.to_lowercase();
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let stem = file.trim_end_matches(".exe");
    let last = id.rsplit(['\\', '/']).next().unwrap_or(&id);
    let ids = last.trim_end_matches(".exe");
    if !stem.is_empty() && !ids.is_empty() && (ids == stem || (ids.len() >= 4 && !ids.contains('!') && stem.contains(ids))) {
        return true;
    }
    // App da loja ("Pacote_hash!App"): o caminho do programa tem o nome do pacote.
    if id.contains('!') {
        if let Some(pkg) = id.split(['_', '!']).next().filter(|p| p.len() >= 4) {
            return path.contains(pkg);
        }
    }
    false
}

const CMD_Q_BASE: usize = 100;
const CMD_PRINT: usize = 110;
const CMD_POS_BASE: usize = 3400;
const CMD_THEME_BASE: usize = 3410;
const CMD_THEME_FOLDER: usize = 3440;
const CMD_PC_SLEEP: usize = 3450;
const CMD_PC_RESTART: usize = 3451;
const CMD_PC_SHUTDOWN: usize = 3452;
const CMD_HIDE: usize = 111;
const CMD_QUIT: usize = 112;
const CMD_LYRICS: usize = 113;
const CMD_SLIM: usize = 114;
const CMD_AUTOSTART: usize = 115;
const CMD_DOCK: usize = 117;
const CMD_BAR: usize = 118;
const CMD_PREFERENCES: usize = 119;
const CMD_BARS: usize = 116;
const CMD_OPEN_HOVER: usize = 120;
const CMD_OPEN_CLICK: usize = 121;
const CMD_SHAPE_ISLAND: usize = 122;
const CMD_SHAPE_NOTCH: usize = 123;
const CMD_SIZE_BASE: usize = 130;
const CMD_MON_PRIMARY: usize = 140;
const CMD_MON_BASE: usize = 141;
/// A ilha vai para o monitor onde o mouse está.
const CMD_MON_FOLLOW: usize = 149;

/// Tamanhos da ilha (nome no menu, fator, valor salvo).
const SIZES: [(&str, f32, &str); 3] = [("Pequena", 0.88, "pequena"), ("Normal", 1.0, "normal"), ("Grande", 1.14, "grande")];

/// Quadros por segundo das barrinhas que dançam com o som.
/// Ritmo das barrinhas e da onda do progresso: ~30 quadros por segundo, sempre um número
/// inteiro de quadros do monitor (24 q/s num monitor de 60 Hz dava 2-3-2-3 quadros: tranquinhos).
const BARS_FPS: f32 = 30.0;

fn anim_interval() -> Duration {
    let p = crate::frameclock::period().max(1.0 / 360.0);
    let n = ((1.0 / BARS_FPS) / p).round().max(1.0);
    // Meio quadro antes: o desenho espera o próximo quadro do monitor de qualquer jeito.
    Duration::from_secs_f32((n - 0.5) * p)
}

const WM_MOUSELEAVE_: u32 = 0x02A3;

static APP: AtomicPtr<App> = AtomicPtr::new(std::ptr::null_mut());
/// Quantas tarefas em segundo plano ainda estão executando `taskbar::hide()`.
static TASKBAR_HIDING: AtomicUsize = AtomicUsize::new(0);

fn app<'a>() -> Option<&'a mut App> {
    let p = APP.load(Ordering::Relaxed);
    if p.is_null() { None } else { Some(unsafe { &mut *p }) }
}

/// Devolve ao Windows a memória que sobrou de um menu, painel ou busca, 3 s depois de fechar.
/// (Uma vez só: outro pedido nesse meio-tempo só adia.)
pub fn schedule_trim() {
    if let Some(a) = app() {
        unsafe {
            let _ = SetTimer(Some(a.hwnd), TIMER_TRIM, 3000, None);
        }
    }
}

/// Janela principal (recebe os avisos das threads curtas).
pub fn main_hwnd() -> HWND {
    app().map(|a| a.hwnd).unwrap_or_default()
}

/// Placa de vídeo, captura e qualidade da ilha, para o menu em vidro. Lido de novo a
/// cada uso (a ilha pode trocar a captura enquanto o menu está aberto).
pub fn menu_env<'a>() -> Option<crate::menu::Env<'a>> {
    let p = APP.load(Ordering::Relaxed);
    if p.is_null() {
        return None;
    }
    unsafe {
        let gfx = (*p).gfx.as_ref()?;
        Some(crate::menu::Env { gpu: &gfx.gpu, capture: (*p).capture.as_ref(), quality: (*p).quality, prints: (*p).print_visible })
    }
}

/// Cada item da barra e a chave dele nas Configurações.
const BAR_ITEMS: [(crate::preferences::Action, topbar::Item); 14] = {
    use crate::preferences::Action as A;
    use topbar::Item as I;
    [
        (A::BarDesktop, I::Desktop),
        (A::BarGear, I::Settings),
        (A::BarPanel, I::Panel),
        (A::BarTrash, I::Trash),
        (A::BarSearch, I::Search),
        (A::BarPower, I::Power),
        (A::BarApp, I::App),
        (A::BarDesks, I::Desks),
        (A::BarFocus, I::Focus),
        (A::BarNet, I::Net),
        (A::BarControl, I::Control),
        (A::BarVolume, I::Volume),
        (A::BarBattery, I::Battery),
        (A::BarLang, I::Lang),
    ]
};

struct Gfx {
    gpu: Gpu,
    surface: Surface,
    glass: GlassRenderer,
    brush: ID2D1SolidColorBrush,
    fonts: Fonts,
    /// Capa atual na placa de vídeo (chave = endereço do Arc da capa).
    /// Capa da música e o "ambiente" dela (a capa reduzida a 12×12, esticada vira o fundo da ilha).
    art: Option<(usize, ID2D1Bitmap1, Option<ID2D1Bitmap1>)>,
    /// A capa que está saindo (troca de música) e o fundo dela.
    art_prev: Option<(ID2D1Bitmap1, Option<ID2D1Bitmap1>)>,
    /// Ícones dos últimos apps que avisaram algo (no máximo 4).
    notice_icons: Vec<(String, ID2D1Bitmap1)>,
}

pub struct App {
    hwnd: HWND,
    hmon: HMONITOR,
    opts: Options,
    gfx: Option<Gfx>,
    capture: Option<Capture>,
    backend: BackendKind,
    quality: Quality,
    params: GlassParams,
    pub island: Island,
    agents: crate::agents::Sessions,
    keep_awake: bool,
    media: Option<Media>,
    volume: Option<VolumeWatcher>,
    privacy: Option<PrivacyWatcher>,
    media_info: Option<MediaInfo>,
    settings: Settings,
    lyrics_on: bool,
    /// Último brilho conhecido da tela interna (%).
    brightness: Option<u32>,
    lyrics: Option<Arc<Lyrics>>,
    lyrics_req: Option<vitral_lyrics::Request>,
    lyrics_seq: usize,
    /// Música para a qual a letra já foi pedida (título, artista, álbum).
    /// Música (título, artista) cuja letra já foi pedida.
    lyrics_for: Option<(String, String)>,
    media_art: Option<Arc<Artwork>>,
    /// Players de música abertos (os pontinhos da ilha).
    players: Vec<vitral_media::Player>,
    /// Volume do programa que toca: (chave no mixer, nível, mudo) e qual player/quando foi lido.
    player_vol: Option<(String, f32, bool)>,
    player_vol_at: Option<(Instant, String)>,
    sleep: Option<SleepTimer>,
    /// Depois que o timer pausou: quando devolver o volume, o nível e de quem.
    sleep_restore: Option<(Instant, f32, Option<String>)>,
    /// Troca de capa: quando começou, a cor de antes e a cor mostrada agora.
    art_changed: Option<Instant>,
    accent_from: [f32; 3],
    accent_shown: [f32; 3],
    /// Teclas do player registradas (mouse sobre a ilha aberta com música).
    media_keys: bool,
    /// Arrastando a capa para fora da ilha: onde pegou e se já virou mini player.
    art_drag: Option<(f32, f32, bool)>,
    cursor: Option<(f32, f32)>,
    tracking: bool,
    user_hidden: bool,
    print_visible: bool,
    hidden_fullscreen: bool,
    /// Modo jogo ativo (algo em tela cheia e o modo ligado no menu).
    game_mode: bool,
    game_overlay: crate::game_overlay::GameOverlay,
    game_overlay_timer: bool,
    /// Jogo em janela escolhido com Ctrl+Alt+Shift+F: a faixa acompanha essa janela.
    game_overlay_pin: Option<HWND>,
    /// Celular (servidor na rede local): só existe enquanto o módulo está ligado.
    phone: Option<crate::phone::Phone>,
    /// Processador do Vitral entre duas leituras do monitor de consumo.
    usage_cpu: std::cell::RefCell<process_stats::CpuMeter>,
    /// Central de saúde: consumo das últimas 24 h (uma amostra a cada 5 min).
    health: crate::health::History,
    health_cpu: process_stats::CpuMeter,
    capture_last: Instant,
    capture_deferred: bool,
    /// Desde quando o fundo está mudando sem parar.
    capture_burst: Instant,
    /// Última vez que um monitor saiu ou voltou.
    desk_display_change: Option<Instant>,
    /// Primeiro aviso da troca de monitores em andamento.
    display_since: Option<Instant>,
    /// O que precisa voltar quando a placa de vídeo responder.
    gfx_lost: Option<GfxLost>,
    /// Reinícios recentes da placa de vídeo.
    gfx_resets: Vec<Instant>,
    capture_tries: usize,
    stress: Option<Stress>,
    /// Papel de parede animado/vídeo e widgets (thread própria; None = desligado).
    desktop: Option<vitral_desktop::Desktop>,
    /// Observador dos balões de notificação do Windows (None = desligado).
    toasts: Option<crate::toasts::Watcher>,
    google: Option<crate::googlebar::Watcher>,
    toast_read_at: Option<Instant>,
    toast_last: Option<(String, Instant)>,
    /// App com o microfone aberto agora e o último já avisado.
    mic_app: Option<String>,
    mic_told: Option<(String, Instant)>,
    born: Instant,
    /// Atalhos de links da ilha (None = ainda não lidos de `links.txt`).
    links: Option<Vec<String>>,
    /// Aba de notas: caixa de texto, nota sendo editada (None = nova) e se está digitando.
    note_edit: Option<crate::textedit::TextEdit>,
    note_id: Option<u64>,
    note_focus: bool,
    /// Quantas notas da lista ficaram para cima (rodinha do mouse sobre a lista).
    note_scroll: usize,
    /// Ctrl+F na nota: a caixa vira busca e a lista mostra só as notas com o texto.
    note_query: Option<crate::textedit::TextEdit>,
    /// Link copiado (lido no máximo a cada 1,5 s: não abre a área de transferência a cada quadro).
    copied_cache: std::cell::RefCell<Option<(Instant, Option<String>)>>,
    /// Saídas de som (lidas ao abrir a aba de som).
    audio_outs: Vec<vitral_system::audio::Output>,
    /// Linha da lista que acabou de ser usada (mostra um ✓ por um instante).
    list_flash: Option<(usize, Instant)>,
    /// Última vez que o brilho foi mandado ao arrastar (evita mandar a cada pixel).
    bright_sent: Option<Instant>,
    battery_saver: bool,
    dirty: bool,
    bg_dirty: bool,
    last_bg_update: Instant,
    last_frame: Instant,
    settle_at: Option<Instant>,
    settle_frame: bool,
    /// Escala final = DPI do monitor × tamanho escolhido.
    scale: f32,
    dpi: f32,
    size_k: f32,
    /// Barrinhas que dançam com o som (ligável no menu).
    bars_on: bool,
    levels: [f32; 3],
    /// Fase da onda do progresso: anda com o relógio (não com a posição da música, que vem
    /// aos saltos do Windows).
    wave_phase: f32,
    /// Posição da música mostrada (s) e quando foi calculada: desliza até a do Windows, que
    /// chega aos saltinhos, em vez de pular.
    shown_pos: Option<(f32, Instant)>,
    /// Arrastando o marcador do progresso: onde ele está (0..1); solta = pula para lá.
    seek_drag: Option<f32>,
    /// Último estado da energia: (na tomada, %).
    power: Option<(bool, u8)>,
    /// Menor aviso de bateria fraca já dado nesta descarga (20 ou 10).
    low_warned: u8,
    timer_minutes: u32,
    /// Menu do botão direito aberto (a ilha não se coloca por cima dele).
    menu_open: bool,
    /// Dock (None = desligado).
    dock: Option<Dock>,
    /// Um dock em cada um dos outros monitores (só com a opção ligada).
    extra_docks: Vec<Dock>,
    /// Quais docks extras precisam de quadro agora.
    extra_due: Vec<bool>,
    /// Fundo do vidro leve da ilha.
    island_light: crate::lightglass::Slot,
    /// Neve ou chuva no dock: o que cai agora, e se é hora de um quadro.
    fall: Option<crate::dockweather::Fall>,
    want_fall: bool,
    /// "Mostrar" do efeito gênio: a janela que precisa voltar do dock.
    genie_demo: Option<HWND>,
    /// "Mostrar" da neve: até quando ela cai mesmo desligada.
    fall_demo: Option<Instant>,
    /// Barra superior (None = desligada).
    topbar: Option<TopBar>,
    /// Busca rápida aberta (Alt+Espaço); fechada = None.
    launcher: Option<crate::launcher::Launcher>,
    /// A busca está no meio de um desenho, que pode processar mensagens no meio (ao carregar ícones).
    launcher_busy: bool,
    /// O Alt+Tab está no meio de um desenho; teclas que chegarem esperam em `switch_queue`.
    switcher_busy: bool,
    switch_queue: Vec<usize>,
    /// Pediram para fechar a busca durante o desenho: ela fecha logo depois.
    launcher_close_pending: bool,
    /// Histórico de cópias, prompts e listas da busca (None = busca desligada).
    search: Option<crate::launcher::SearchData>,
    /// Alt+Tab do Vitral (só existe enquanto o Alt está apertado) e ícones das janelas.
    switcher: Option<crate::switcher::Switcher>,
    tiler: crate::tiling::Tiler,
    tile_keys: bool,
    /// Alt+1 a Alt+9 registrados.
    dock_keys: bool,
    rules: crate::rules::Rules,
    rules_hook: Option<HWINEVENTHOOK>,
    rule_pending: Vec<isize>,
    /// Última saída de som avisada (para não repetir o aviso).
    last_audio_device: Option<(String, Instant)>,
    /// Atividades na ilha (cópias, instaladores, downloads, bateria de periféricos) ligadas.
    island_activities: bool,
    /// Atividades do vigia e envios do celular (a ilha mostra as duas listas juntas).
    scan_tasks: Vec<crate::activity::Task>,
    phone_tasks: Vec<crate::activity::Task>,
    /// Aparelhos que conversaram com o PC desde que o celular ligou.
    phone_devices: Vec<(std::net::IpAddr, String)>,
    /// Apps e janelas da última lista mandada ao celular (ele só pode agir nesses).
    phone_apps: Vec<String>,
    phone_wins: Vec<isize>,
    /// Vitral Flow: regras, liga/desliga geral, efeitos valendo e a regra aberta no editor.
    flow: crate::flow::Flow,
    flow_on: bool,
    flow_fx: crate::flow::Effects,
    flow_editing: Option<usize>,
    flow_game: bool,
    flow_meeting: bool,
    flow_monitors: usize,
    flow_last_arrival: Option<(String, Instant)>,
    /// Organização das janelas por conjunto de monitores (só com a ação "Restaurar janelas").
    layouts: crate::layouts::Layouts,
    layout_hold: Option<Instant>,
    layout_saved: Option<Instant>,
    /// Mudanças feitas nas Configurações enquanto estão abertas (para o Desfazer).
    pref_undo: Vec<prefundo::Undo>,
    /// Vitral Command: tradução esperando o Ctrl+C, desligar/suspender programado (true = suspender),
    /// "acordado" (None dentro = até mandar parar), janelas que ficaram transparentes e seleção a converter.
    cmd_translate: Option<u32>,
    /// IA no texto: (número da área de transferência antes, janela de origem, ação).
    cmd_ai: Option<(u32, HWND, usize)>,
    /// Janela onde estava o texto (para colar a resposta no lugar).
    ai_source: HWND,
    cmd_power: Option<bool>,
    cmd_awake: Option<Option<Instant>>,
    cmd_layered: Vec<isize>,
    cmd_convert_from: Option<HWND>,
    /// Histórico de cópias em modo privado até este instante.
    clip_private: Option<Instant>,
    /// Resultado do OCR do print (thread de trabalho).
    cmd_ocr: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Estado conhecido de Caps Lock e Num Lock.
    locks: Option<(bool, bool)>,
    /// Periféricos já avisados de bateria fraca (avisa de novo só depois de carregar).
    battery_warned: Vec<String>,
    /// Bateria dos periféricos (nome, %), para o widget de baterias.
    peripheral_batteries: Vec<(String, u8)>,
    /// Última vez que o próximo compromisso foi conferido.
    event_checked: Option<Instant>,
    switch_icons: HashMap<isize, Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>>,
    /// Atalho que abriu a busca (o primeiro livre).
    search_key: &'static str,
    /// Colar nesta janela assim que ela estiver na frente (tentativas restantes).
    paste_to: Option<(HWND, u8)>,
    want_bar: bool,
    /// Ícones da bandeja (só com a barra superior ligada).
    tray: Option<Box<Tray>>,
    /// Pomodoro, tarefas, notas, lembretes, clima e agenda (só com a barra superior).
    prod: Option<crate::prod::Prod>,
    /// O temporizador da ilha está mostrando o Pomodoro.
    pomo_timer: bool,
    net: Option<NetworkWatcher>,
    /// Contagem do relógio da barra (a rede é relida a cada 30 s).
    bar_ticks: u32,
    /// O próprio Vitral pediu os ícones de novo: esse "TaskbarCreated" não é o Explorer reiniciando.
    ignore_taskbar_created_until: Option<Instant>,
    want_island: bool,
    want_dock: bool,
    /// Regiões que a captura vigia (ilha + dock + barra) e de quem é cada uma.
    regions: Vec<RECT>,
    region_owner: Vec<Owner>,
    /// A barra de tarefas do Windows está escondida pelo Vitral.
    taskbar_hidden: bool,
    /// Aguardando o `vitral-guard` devolver a barra e confirmar este PID antes de esconder de novo.
    pending_taskbar_hide: bool,
    /// Vezes em que o Vitral escondeu a barra de novo depois de o vigia devolvê-la por uma travada curta.
    bar_reclaims: Vec<Instant>,
    /// Atalho de emergência: a barra do Windows fica à mostra até o Vitral abrir de novo (ou você pedir).
    bar_paused: bool,
    /// Luz noturna do Vitral (cores mais quentes à noite).
    night: crate::sunlight::NightLight,
    /// Aviso do Windows quando a lixeira muda (só com a barra superior ligada).
    trash_watch: Option<u32>,
    /// O `vitral-guard` já confirmou a passagem de bastão para este processo.
    guard_ready: bool,
    guard: Option<std::process::Child>,
    /// Gancho que esconde a barra na hora em que o Explorer a mostra.
    tray_hook: Option<HWINEVENTHOOK>,
    msg_taskbar_created: u32,
    msg_bar_returned: u32,
    msg_guard_ready: u32,
    /// Modo de segurança: abriu depois de 2 falhas seguidas.
    safe_mode: bool,
    /// Notificações só na ilha (balões e aviso de volume do Windows fora da tela).
    only_island: bool,
    win_rect: RECT,
    region: Option<(i32, i32, i32, i32, i32)>,
    start: Instant,
    first_frame_ms: Option<u128>,
    frames: u64,
    bg_updates: u64,
}

fn island_params() -> GlassParams {
    let mut p = GlassParams::default();
    // Ilha mais escura que o dock para o texto branco ficar legível sobre qualquer fundo.
    p.tint = [0.04, 0.045, 0.06, 0.46];
    p.body_alpha = 0.9;
    p.shadow_opacity = 0.0;
    p.refraction = 14.0;
    p.edge_width = 12.0;
    p.cursor_radius = 70.0;
    p.cursor_intensity = 0.07;
    p
}

/// Retângulo da janela da ilha: no topo do monitor (área inteira, não só a útil), no meio
/// ou num canto; nas laterais, encostada na borda um pouco acima do meio da tela.
fn place_on(hmon: HMONITOR, scale: f32, pos: island::Pos, below: i32) -> RECT {
    let m = sys::monitor_info(hmon).rcMonitor;
    let w = (island::WIN_W * scale).round() as i32;
    let h = (island::WIN_H * scale).round() as i32;
    let left = match pos {
        island::Pos::Center => (m.left + m.right) / 2 - w / 2,
        island::Pos::TopLeft | island::Pos::SideLeft => m.left,
        island::Pos::TopRight | island::Pos::SideRight => m.right - w,
    };
    let top = if pos.side() { m.top + ((m.bottom - m.top - h) as f32 * 0.38) as i32 } else { m.top + below };
    RECT { left, top, right: left + w, bottom: top + h }
}

pub fn run(opts: Options, start: Instant) -> i32 {
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let wc_dock = WNDCLASSEXW { lpfnWndProc: Some(dock_wndproc), lpszClassName: dock::CLASS_NAME, ..wc };
        RegisterClassExW(&wc_dock);
        let wc_panel = WNDCLASSEXW { lpfnWndProc: Some(panel_wndproc), lpszClassName: crate::glasswin::CLASS_NAME, ..wc };
        let wc_game = WNDCLASSEXW {
            lpfnWndProc: Some(crate::game_overlay::wndproc),
            lpszClassName: crate::game_overlay::CLASS_NAME,
            ..wc
        };
        let _ = RegisterClassExW(&wc_game);
        // Clique duplo avisado à parte e ícone próprio na barra e no Alt+Tab.
        RegisterClassExW(&WNDCLASSEXW { lpszClassName: crate::explorer::CLASS_NAME, style: CS_DBLCLKS, ..wc_panel });
        RegisterClassExW(&wc_panel);

        // Modo de segurança: duas aberturas seguidas que não chegaram a 30 s.
        let tests = opts.demo.is_some() || opts.quit_after.is_some();
        let fails = if tests { 0 } else { start_count() };
        let safe_mode = fails >= 2;
        if safe_mode {
            log::warn!("MODO DE SEGURANÇA: o VitralNT falhou {fails} vezes seguidas ao abrir; abrindo sem esconder a barra e com vidro estático");
        }

        let all = sys::monitors();
        let hmon = match opts.monitor {
            Some(i) if i < all.len() => all[i],
            _ => sys::primary_monitor(),
        };
        let r = place_on(hmon, 1.0, island::Pos::Center, 0);
        let hwnd = match CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            CLASS_NAME,
            w!("VitralNT"),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log::error!("não deu para criar a janela da ilha: {e}");
                return 1;
            }
        };
        let _watchdog_window = watchdog::WindowGuard::attach(hwnd);
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let r = place_on(hmon, scale, island::Pos::Center, 0);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
        if !opts.prints {
            if let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) {
                log::warn!("WDA_EXCLUDEFROMCAPTURE indisponível: {e}");
            }
        }

        let mut settings = Settings::load();
        let recovered = settings.take_recovered();
        if let Some(c) = &recovered {
            log::warn!("configurações estragadas ou sumidas: voltando da cópia {}", c.display());
            settings.save_later();
        }
        let lang = vitral_core::i18n::apply_setting(opts.idioma.as_deref().or(settings.get("idioma")));
        log::info!("idioma: {}", lang.code());
        crate::appearance::refresh(&settings);
        crate::appearance::refresh_look(&settings);
        crate::sounds::set_enabled(settings.get_bool("sons_vidro", false));
        let ilha_escondida = settings.get_bool("ilha_escondida", false) && !tests;
        let app = Box::new(App {
            hwnd,
            hmon,
            backend: opts.backend.unwrap_or_else(BackendKind::auto),
            quality: if opts.quality_set { opts.quality } else { settings.get("qualidade").and_then(Quality::from_label).unwrap_or(opts.quality) },
            print_visible: opts.prints || settings.get_bool("aparecer_nos_prints", false),
            lyrics_on: settings.get_bool("letras", true),
            usage_cpu: std::cell::RefCell::new(process_stats::CpuMeter::new()),
            health: Default::default(),
            health_cpu: process_stats::CpuMeter::new(),
            capture_last: Instant::now(),
            capture_deferred: false,
            capture_burst: Instant::now(),
            desk_display_change: None,
            display_since: None,
            gfx_lost: None,
            gfx_resets: Vec::new(),
            capture_tries: 0,
            stress: None,
            settings,
            lyrics: None,
            lyrics_req: None,
            brightness: None,
            lyrics_seq: 0,
            lyrics_for: None,
            opts,
            gfx: None,
            capture: None,
            params: island_params(),
            island: Island::new(),
            agents: Default::default(),
            keep_awake: false,
            media: None,
            volume: None,
            privacy: None,
            media_info: None,
            media_art: None,
            players: Vec::new(),
            player_vol: None,
            player_vol_at: None,
            sleep: None,
            sleep_restore: None,
            art_changed: None,
            accent_from: [0.85, 0.85, 0.9],
            accent_shown: [0.85, 0.85, 0.9],
            media_keys: false,
            art_drag: None,
            cursor: None,
            tracking: false,
            user_hidden: ilha_escondida,
            hidden_fullscreen: false,
            game_mode: false,
            game_overlay: Default::default(),
            game_overlay_timer: false,
            game_overlay_pin: None,
            phone: None,
            desktop: None,
            toasts: None,
            google: None,
            toast_read_at: None,
            toast_last: None,
            mic_app: None,
            mic_told: None,
            born: Instant::now(),
            links: None,
            note_edit: None,
            note_id: None,
            note_focus: false,
            note_scroll: 0,
            note_query: None,
            copied_cache: std::cell::RefCell::new(None),
            audio_outs: Vec::new(),
            list_flash: None,
            bright_sent: None,
            battery_saver: false,
            dirty: true,
            bg_dirty: true,
            last_bg_update: Instant::now() - Duration::from_secs(1),
            last_frame: Instant::now(),
            settle_at: None,
            settle_frame: false,
            scale,
            dpi: scale,
            size_k: 1.0,
            bars_on: false,
            levels: [0.0; 3],
            wave_phase: 0.0,
            shown_pos: None,
            seek_drag: None,
            power: None,
            low_warned: 100,
            timer_minutes: 0,
            menu_open: false,
            dock: None,
            extra_docks: Vec::new(),
            extra_due: Vec::new(),
            island_light: Default::default(),
            fall: None,
            want_fall: false,
            genie_demo: None,
            fall_demo: None,
            topbar: None,
            launcher: None,
            launcher_busy: false,
            switcher_busy: false,
            switch_queue: Vec::new(),
            launcher_close_pending: false,
            switcher: None,
            tiler: Default::default(),
            tile_keys: false,
            dock_keys: false,
            rules: crate::rules::Rules::load(),
            rules_hook: None,
            rule_pending: Vec::new(),
            last_audio_device: None,
            island_activities: false,
            scan_tasks: Vec::new(),
            phone_tasks: Vec::new(),
            phone_devices: Vec::new(),
            phone_apps: Vec::new(),
            phone_wins: Vec::new(),
            flow: crate::flow::Flow::load(),
            flow_on: false,
            flow_fx: Default::default(),
            flow_editing: None,
            flow_game: false,
            flow_meeting: false,
            flow_monitors: 0,
            flow_last_arrival: None,
            layouts: Default::default(),
            layout_hold: None,
            layout_saved: None,
            pref_undo: Vec::new(),
            cmd_translate: None,
            cmd_ai: None,
            ai_source: HWND::default(),
            cmd_power: None,
            cmd_awake: None,
            cmd_layered: Vec::new(),
            cmd_convert_from: None,
            clip_private: None,
            cmd_ocr: None,
            locks: None,
            battery_warned: Vec::new(),
            peripheral_batteries: Vec::new(),
            event_checked: None,
            switch_icons: HashMap::new(),
            search: None,
            search_key: "",
            paste_to: None,
            want_bar: false,
            tray: None,
            prod: None,
            pomo_timer: false,
            net: None,
            ignore_taskbar_created_until: None,
            region_owner: Vec::new(),
            bar_ticks: 0,
            want_island: false,
            want_dock: false,
            regions: Vec::new(),
            taskbar_hidden: false,
            pending_taskbar_hide: false,
            bar_reclaims: Vec::new(),
            bar_paused: false,
            night: crate::sunlight::NightLight::new(),
            trash_watch: None,
            guard_ready: false,
            guard: None,
            tray_hook: None,
            msg_taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            msg_bar_returned: RegisterWindowMessageW(w!("VitralNTBarraDevolvida")),
            msg_guard_ready: RegisterWindowMessageW(vitral_shell::handoff::GUARD_READY_MSG),
            safe_mode,
            only_island: false,
            win_rect: r,
            region: None,
            start,
            first_frame_ms: None,
            frames: 0,
            bg_updates: 0,
        });
        APP.store(Box::into_raw(app), Ordering::Relaxed);
        let app = self::app().unwrap();

        crate::apps::set_notify(hwnd);
        app.island.slim_idle = app.settings.get_bool("ilha_discreta", false);
        app.island.open_on_click_only = app.settings.get("abrir_com") == Some("clique");
        // Notch (colada no topo) é o padrão; a ilha flutuante é a opção.
        app.island.notch = app.settings.get("formato") != Some("ilha");
        app.island.pos = island::Pos::from_key(app.settings.get("ilha_posicao"));
        if app.island.pos != island::Pos::Center {
            app.reposition();
        }
        app.bars_on = app.settings.get_bool("barras_animadas", true);
        app.size_k = SIZES.iter().find(|s| Some(s.2) == app.settings.get("tamanho")).map(|s| s.1).unwrap_or(1.0);
        app.power = power_status();
        if app.opts.demo.is_none() {
            // Monitor escolhido no menu (o --monitor da linha de comando tem prioridade).
            let pick = app.settings.get("monitor").and_then(|v| v.parse::<usize>().ok());
            let all = sys::monitors();
            if app.opts.monitor.is_none() {
                if let Some(h) = pick.and_then(|i| all.get(i.wrapping_sub(1)).copied()) {
                    app.move_to_monitor(h);
                }
            }
        }
        if app.size_k != 1.0 {
            app.scale = app.dpi * app.size_k;
            app.reposition();
        }
        // Abrir com o Windows: ligado por padrão. Testes e medições não mexem no registro.
        if app.opts.demo.is_none() && app.opts.quit_after.is_none() {
            let mut on = app.settings.get_bool("abrir_com_windows", true);
            if on && autostart::blocked_by_task_manager() {
                log::info!("abrir com o Windows foi desativado no Gerenciador de Tarefas; respeitando");
                on = false;
            }
            app.settings.set_bool("abrir_com_windows", on);
            app.save_settings();
            autostart::sync(on);
        }
        if let Err(e) = app.init_graphics() {
            log::error!("falha ao iniciar a parte gráfica: {e}");
            return 1;
        }
        // Demonstrações com dados próprios (música de exemplo, temporizador, ilha aberta) não leem a música real.
        if !app.opts.demo.as_deref().is_some_and(|d| d.starts_with("musica") || d.starts_with("temporizador") || d == "aberta") {
            app.media = Some(Media::start(hwnd));
        }
        match VolumeWatcher::start(hwnd) {
            Ok(v) => {
                log::info!("volume: acompanhando {:?}, saída {:?}", v.get(), v.device());
                app.volume = Some(v)
            }
            Err(e) => log::warn!("volume: indisponível ({e})"),
        }
        match PrivacyWatcher::start(hwnd) {
            Ok(p) => app.privacy = Some(p),
            Err(e) => log::warn!("câmera/microfone: indisponível ({e})"),
        }
        let m = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
        for (id, k) in [(HK_TOGGLE, 'I'), (HK_QUIT, 'Q'), (HK_GAME_OVERLAY, 'F'), (HK_BROWSER, 'B'), (HK_PREFERENCES, 'S'), (HK_CONTROL, 'C')] {
            if let Err(e) = RegisterHotKey(Some(hwnd), id, m, k as u32) {
                log::warn!("atalho Ctrl+Alt+Shift+{k} indisponível: {e}");
            }
        }
        if !tests {
            app.register_mic_key();
            app.island.mic_muted = vitral_system::mic::is_muted().unwrap_or(false);
        }
        if !tests && app.settings.get_bool("celular", false) {
            app.start_phone();
        }
        if !tests {
            app.sync_desktop();
            app.sync_toasts();
            app.sync_google();
        }
        if !tests && app.settings.get_bool("busca_rapida", true) {
            app.search = Some(crate::launcher::SearchData::load());
            app.register_search_key();
            if app.settings.get_bool("historico_copias", true) {
                let _ = windows::Win32::System::DataExchange::AddClipboardFormatListener(hwnd);
            }
            crate::shelf::accept_drops(hwnd);
        }
        if !tests {
            app.apply_window_keys();
            app.sync_rules_hook();
            app.apply_converter();
            app.apply_quicklook();
            app.apply_explorer();
            app.apply_explorer_apps();
            // Primeiro uso (ou primeira vez nesta versão): as boas-vindas, um instante depois de abrir.
            if !app.settings.get_bool("boas_vindas_vistas", false) {
                let _ = SetTimer(Some(hwnd), TIMER_WELCOME, 1500, None);
            }
            app.apply_assistant();
            app.apply_island_activities();
            app.flow_init();
        }
        app.island.priority = island::Priority::from_key(app.settings.get("ilha_prioridade"));
        // Aberto pelo "Adicionar aos apps do Vitral" do Explorer com o Vitral fechado.
        if let Some((file, pin)) = app.opts.add_app.take() {
            app.add_app(&file, pin);
        }
        // Aberto pelo botão direito do Explorer com o Vitral fechado: já mostra a roda.
        if !app.opts.convert.is_empty() {
            let files = std::mem::take(&mut app.opts.convert);
            let mut at = POINT::default();
            let _ = GetCursorPos(&mut at);
            app.open_converter(files, at, false, true);
        }
        let _ = SetTimer(Some(hwnd), TIMER_FULLSCREEN, 2000, None);
        if let Some(s) = app.opts.quit_after {
            let _ = SetTimer(Some(hwnd), TIMER_QUIT, (s * 1000.0) as u32, None);
        }
        let _ = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
        let _ = RegisterPowerSettingNotification(HANDLE(hwnd.0), &GUID_POWER_SAVING_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE);
        // Cada 1% da bateria e o carregador: em alguns PCs o aviso antigo (PBT_APMPOWERSTATUSCHANGE)
        // só chega ao ligar ou desligar o carregador, e o número ficava parado.
        for g in [&GUID_BATTERY_PERCENTAGE_REMAINING, &GUID_ACDC_POWER_SOURCE] {
            let _ = RegisterPowerSettingNotification(HANDLE(hwnd.0), g, DEVICE_NOTIFY_WINDOW_HANDLE);
        }
        // Brilho da tela do notebook (monitores externos não avisam).
        let _ = RegisterPowerSettingNotification(HANDLE(hwnd.0), &GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS, DEVICE_NOTIFY_WINDOW_HANDLE);
        if !tests {
            let _ = SetTimer(Some(hwnd), TIMER_STARTED_OK, 30_000, None);
        }
        if app.safe_mode {
            app.quality = Quality::Economia;
        }
        // Aviso de atualização: a Loja ou o winget trocaram a versão desde a última abertura.
        if !tests && app.opts.demo.is_none() {
            let now_v = env!("CARGO_PKG_VERSION");
            let prev = app.settings.get("versao").map(String::from);
            if prev.as_deref() != Some(now_v) {
                if let Some(p) = prev {
                    log::info!("VitralNT atualizado: {p} → {now_v}");
                    let text = crate::text::trf("Nova versão {}", now_v);
                    app.island.show_popup(Popup::Agent { name: "VitralNT".into(), working: false, text }, Instant::now());
                }
                app.settings.set("versao", now_v);
                app.save_settings();
            }
        }
        // Barra de tarefas: escondida só se o usuário pediu (e nunca no modo de segurança ou em testes).
        // Versões antigas gravavam "não esconder" sozinhas ao desligar ou reiniciar o dock: volta ao padrão uma vez.
        if !tests && !app.settings.get_bool("barra_revista", false) {
            if !app.settings.get_bool("esconder_barra", true) {
                log::info!("a barra do Windows volta a ficar escondida (a opção tinha sido desligada numa versão antiga)");
                app.settings.set_bool("esconder_barra", true);
            }
            app.settings.set_bool("barra_revista", true);
            app.save_settings();
        }
        let want_hidden = !tests && !app.safe_mode && app.settings.get_bool("dock", true) && app.settings.get_bool("esconder_barra", true);
        if want_hidden {
            app.set_taskbar_hidden(true);
        } else if !crate::options::side_demo() && vitral_shell::taskbar::saved().is_some() {
            log::info!("a barra tinha ficado escondida de uma vez anterior; devolvendo");
            vitral_shell::taskbar::restore();
        }
        // Dock: ligado por padrão; nas demonstrações só aparece na demo \"dock\".
        let dock_on = match app.opts.demo.as_deref() {
            Some(d) => d.starts_with("dock"),
            None => app.settings.get_bool("dock", true),
        };
        if dock_on {
            app.start_dock();
        }
        // Barra superior: ligada por padrão; nas demonstrações só nas demos "barra".
        let bar_on = match app.opts.demo.as_deref() {
            Some(d) => d.starts_with("barra"),
            None => app.settings.get_bool("barra_superior", true),
        };
        if bar_on {
            app.start_topbar();
        }
        let _ = SetWinEventHook(0x8017, 0x8018, None, Some(on_cloak), 0, 0, WINEVENT_OUTOFCONTEXT);
        let _ = SetWinEventHook(EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND, None, Some(on_moved), 0, 0, WINEVENT_OUTOFCONTEXT);
        let _ = SetWinEventHook(EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZEEND, None, Some(on_moved), 0, 0, WINEVENT_OUTOFCONTEXT);
        if let Some(d) = app.opts.demo.clone() {
            app.demo(&d);
        }
        if recovered.is_some() && !tests {
            use vitral_core::i18n::tr;
            app.cmd_popup(tr("Configurações recuperadas").into_owned(), tr("O arquivo estava estragado; o VitralNT usou a cópia guardada.").into_owned());
        }
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        log::info!("ilha pronta no monitor {:?} (escala {scale})", sys::monitor_info(hmon).rcMonitor);
        main_loop()
    }
}

/// O que estava aberto quando a placa de vídeo parou.
struct GfxLost {
    dock: bool,
    bar: bool,
    mini: bool,
    prefs: bool,
    /// Pastas que estavam abertas no explorador.
    explorer: Option<crate::explorer::Session>,
    tries: usize,
    /// A barra do Windows foi devolvida enquanto isso.
    taskbar_back: bool,
}

/// Teste de estresse: passo atual, falhas de propósito e os números do começo.
struct Stress {
    step: usize,
    fail_next: u32,
    home: HMONITOR,
    dock: bool,
    bar: bool,
    handles: Option<(u32, u32, u32, f64)>,
    worst_ms: u128,
}

/// A placa de vídeo reiniciou, travou ou foi trocada: só refazendo tudo.
fn device_lost(e: &windows_core::Error) -> bool {
    const RECREATE_TARGET: windows_core::HRESULT = windows_core::HRESULT(0x8899_000Cu32 as i32);
    [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DRIVER_INTERNAL_ERROR, RECREATE_TARGET].contains(&e.code())
}

/// Quem é dono de cada região vigiada pela captura.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Island,
    Dock,
    Bar,
    Launcher,
    Switcher,
    Prefs,
    Conv,
    Assist,
    Mini,
}

enum Action {
    Render,
    WaitMs(u32),
    Idle,
}

fn main_loop() -> i32 {
    let mut msg = MSG::default();
    loop {
        unsafe {
            watchdog::progress(watchdog::Ui::Messages);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    watchdog::detach_window();
                    watchdog::idle();
                    return app().map(|a| a.finish()).unwrap_or(0);
                }
                let _ = TranslateMessage(&msg);
                let (t0, cpu) = (Instant::now(), crate::health::thread_cpu_ms());
                DispatchMessageW(&msg);
                let took = t0.elapsed();
                if took >= Duration::from_millis(100) {
                    crate::health::note_message(msg.message, msg.wParam.0, took, crate::health::thread_cpu_ms() - cpu);
                }
                watchdog::progress(watchdog::Ui::Messages);
            }
            let Some(app) = app() else { return 1 };
            crate::keyhook::beat();
            match app.next_action(Instant::now()) {
                Action::Render => {
                    watchdog::busy(watchdog::Ui::Drawing);
                    if app.want_island {
                        watchdog::busy(watchdog::Ui::DrawIsland);
                        if let Some(g) = &app.gfx {
                            let _ = WaitForSingleObjectEx(g.surface.waitable(), 100, true);
                        }
                        let t0 = Instant::now();
                        app.frame();
                        crate::health::note("Ilha", t0.elapsed());
                    }
                    if app.want_dock {
                        watchdog::busy(watchdog::Ui::DrawDock);
                        if let Some(h) = app.dock.as_ref().and_then(|d| d.waitable()) {
                            let _ = WaitForSingleObjectEx(h, 100, true);
                        }
                        let t0 = Instant::now();
                        app.dock_frame();
                        crate::health::note("Dock", t0.elapsed());
                    }
                    if app.extra_due.contains(&true) {
                        watchdog::busy(watchdog::Ui::DrawDock);
                        let t0 = Instant::now();
                        app.extra_dock_frames();
                        crate::health::note("Docks extras", t0.elapsed());
                    }
                    if app.want_fall {
                        app.fall_frame();
                    }
                    if crate::genie::busy() {
                        let t0 = Instant::now();
                        app.genie_frame();
                        crate::health::note("Efeito gênio", t0.elapsed());
                    }
                    if crate::overview::dirty() {
                        app.overview_frame();
                    }
                    if crate::dockcard::dirty() {
                        app.card_frame();
                    }
                    if app.want_bar {
                        watchdog::busy(watchdog::Ui::DrawBar);
                        if let Some(b) = &app.topbar {
                            let _ = WaitForSingleObjectEx(b.waitable(), 100, true);
                        }
                        let t0 = Instant::now();
                        app.bar_frame();
                        crate::health::note("Barra superior", t0.elapsed());
                    }
                    watchdog::busy(watchdog::Ui::DrawPanels);
                    if app.launcher.as_ref().is_some_and(|l| l.dirty) {
                        watchdog::busy(watchdog::Ui::Launcher);
                        let t0 = Instant::now();
                        app.launcher_frame();
                        crate::health::note("Busca", t0.elapsed());
                    }
                    if crate::preferences::dirty() {
                        let t0 = Instant::now();
                        app.prefs_frame();
                        crate::health::note("Configurações", t0.elapsed());
                    }
                    if crate::convwheel::dirty() {
                        app.conv_frame();
                    }
                    if crate::miniplayer::dirty() {
                        let t0 = Instant::now();
                        app.mini_frame();
                        crate::health::note("Mini player", t0.elapsed());
                    }
                    if crate::quicklook::dirty() || crate::welcome::dirty() {
                        if let Some(g) = &app.gfx {
                            crate::quicklook::frame(&g.gpu, app.capture.as_ref(), app.quality);
                            crate::welcome::frame(&g.gpu, app.capture.as_ref(), app.quality);
                        }
                    }
                    if crate::explorer::dirty() {
                        if let Some(g) = &app.gfx {
                            let t0 = Instant::now();
                            crate::explorer::frame(&g.gpu, app.quality);
                            crate::health::note("Explorador", t0.elapsed());
                        }
                    }
                    if crate::assistant::dirty() {
                        let t0 = Instant::now();
                        app.assist_frame();
                        crate::health::note("Assistente", t0.elapsed());
                    }
                    if app.switcher.as_ref().is_some_and(|s| s.dirty && s.show_at().is_none_or(|t| t <= Instant::now())) {
                        let t0 = Instant::now();
                        app.switcher_frame();
                        crate::health::note("Alt+Tab", t0.elapsed());
                    }
                }
                Action::WaitMs(ms) => {
                    watchdog::idle();
                    MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
                Action::Idle => {
                    watchdog::idle();
                    MsgWaitForMultipleObjectsEx(None, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                }
            }
        }
    }
}

impl App {
    fn visible(&self) -> bool {
        !self.user_hidden && !self.hidden_fullscreen
    }

    fn live(&self) -> bool {
        self.visible() && self.glass_live() && crate::appearance::live_glass(crate::appearance::Surface::Island)
    }

    /// O vidro pode usar a captura agora (sem contar se a ilha está visível)?
    fn glass_live(&self) -> bool {
        self.quality.uses_capture() && !crate::appearance::high_contrast() && !self.print_visible && !self.battery_saver && !self.flow_fx.eco && !self.hidden_fullscreen && !self.gfx_calm() && !crate::lightglass::on()
    }

    /// Alguém precisa da captura: a ilha visível ou o dock aparecendo.
    fn capture_wanted(&self) -> bool {
        use crate::appearance::{Surface, live_glass};
        let anything = self.visible() || self.dock.is_some() || self.topbar.is_some();
        // Só captura a tela se alguma parte visível usa o vidro ao vivo (todas desligadas: 0 captura).
        self.glass_live()
            && ((self.visible() && live_glass(Surface::Island))
                || (self.dock.is_some() && live_glass(Surface::Dock))
                || (self.topbar.is_some() && live_glass(Surface::Bar))
                || (anything && live_glass(Surface::Panels)))
    }

    fn effective_quality(&self) -> Quality {
        if self.live() { self.quality } else { Quality::Economia }
    }

    /// Refaz a parte gráfica; o assistente fixo é aberto de novo na placa nova.
    fn init_graphics(&mut self) -> windows_core::Result<()> {
        let reopen = crate::assistant::is_pinned();
        crate::assistant::close();
        let r = self.init_graphics_inner();
        if r.is_ok() && reopen {
            self.open_assistant(true);
        }
        r
    }

    /// A placa reiniciou várias vezes há pouco: vidro simples até ela sossegar.
    fn gfx_calm(&self) -> bool {
        self.gfx_resets.len() >= CALM_AFTER
    }

    /// Um desenho falhou. Se foi a placa de vídeo, refaz tudo; devolve se foi.
    fn on_draw_error(&mut self, part: &str, e: &windows_core::Error) -> bool {
        let removed = self.gfx.as_ref().is_some_and(|g| unsafe { g.gpu.device.GetDeviceRemovedReason() }.is_err());
        if !removed && !device_lost(e) {
            log::warn!("{part}: erro ao desenhar: {e}");
            return false;
        }
        log::warn!("a placa de vídeo reiniciou ({part}: {e}); recriando tudo");
        self.graphics_lost();
        true
    }

    fn graphics_lost(&mut self) {
        let now = Instant::now();
        self.gfx_resets.retain(|t| now.duration_since(*t) < CALM_WINDOW);
        self.gfx_resets.push(now);
        if self.gfx_resets.len() == CALM_AFTER {
            log::warn!("a placa de vídeo reiniciou {CALM_AFTER} vezes em 10 min: vidro simples até ela sossegar");
        }
        self.rebuild_graphics();
    }

    /// Fecha tudo o que foi feito na placa que está indo embora. Uma janela antiga desenhada com
    /// a placa nova derruba o programa inteiro (dentro do driver).
    fn close_gpu_windows(&mut self) {
        crate::menu::gpu_changed();
        crate::miniplayer::close();
        crate::preferences::close();
        crate::quicklook::close();
        crate::convwheel::close();
        crate::welcome::close();
        crate::genie::clear();
        crate::overview::close();
        crate::dockweather::close();
        crate::dockcard::drop_now();
        self.island_light = Default::default();
        if self.launcher_busy {
            self.launcher_close_pending = true;
        } else if let Some(l) = self.launcher.take() {
            drop(l);
            if let Some(d) = &mut self.search {
                d.closed();
            }
        }
        if !self.switcher_busy {
            self.switcher = None;
        }
        self.switch_icons.clear();
        if let Some(t) = &mut self.tray {
            t.reset_bitmaps();
        }
        crate::fadeout::clear();
    }

    /// Refaz a parte gráfica e o que depender dela. O que não voltar é tentado de novo depois.
    fn rebuild_graphics(&mut self) {
        if self.gfx_lost.is_none() {
            let (mini, prefs) = (crate::miniplayer::is_open(), crate::preferences::is_open());
            self.gfx_lost = Some(GfxLost { dock: self.dock.is_some(), bar: self.topbar.is_some(), mini, prefs, explorer: crate::explorer::suspend(), tries: 0, taskbar_back: false });
        }
        self.retry_graphics();
    }

    fn retry_graphics(&mut self) {
        self.close_gpu_windows();
        let r = self.init_graphics();
        let Some(mut lost) = self.gfx_lost.take() else { return };
        if r.is_ok() {
            if lost.dock && self.dock.is_none() {
                self.start_dock();
            }
            if lost.bar && self.topbar.is_none() {
                self.start_topbar();
            }
        }
        let back = r.is_ok() && (!lost.dock || self.dock.is_some()) && (!lost.bar || self.topbar.is_some());
        if !back {
            lost.tries += 1;
            let wait = RETRY_SECS[(lost.tries - 1).min(RETRY_SECS.len() - 1)];
            let why = r.err().map_or("o dock ou a barra não abriram".to_string(), |e| e.to_string());
            log::warn!("parte gráfica: tentativa {} não deu ({why}); de novo em {wait} s", lost.tries);
            // Nunca sem dock e sem barra ao mesmo tempo.
            if lost.tries >= TASKBAR_AFTER && self.taskbar_hidden {
                self.set_taskbar_hidden(false);
                lost.taskbar_back = true;
            }
            self.gfx_lost = Some(lost);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_GFX_RETRY, wait * 1000, None);
            }
            return;
        }
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_GFX_RETRY);
        }
        if lost.taskbar_back {
            self.set_taskbar_hidden(true);
        }
        if lost.mini && !crate::miniplayer::is_open() {
            self.toggle_mini(None);
        }
        if lost.prefs && !crate::preferences::is_open() {
            self.open_preferences();
        }
        if let (Some(old), Some(g)) = (lost.explorer.take(), &self.gfx) {
            if let Err(e) = crate::explorer::reopen(&g.gpu, self.explorer_prefs(), old) {
                log::warn!("explorador: não voltou ({e})");
            }
        }
        if lost.tries > 0 {
            log::info!("parte gráfica de volta depois de {} tentativa(s)", lost.tries + 1);
        }
        self.redraw_everything();
    }

    /// O PC acordou da suspensão e já deu tempo de tudo voltar: confere uma vez cada coisa.
    fn on_resumed(&mut self) {
        log::info!("o PC acordou: conferindo monitores, vidro, barra, rede e horários");
        self.capture_tries = 0;
        if self.gfx_lost.is_some() {
            self.retry_graphics();
        }
        self.display_settled();
        if let Some(b) = &mut self.topbar {
            b.check_reserved_soon();
        }
        if let Some(n) = &self.net {
            n.refresh();
        }
        if self.settings.get("clima_cidade").is_some_and(|c| !c.trim().is_empty()) {
            if let Some(p) = &mut self.prod {
                p.refresh_weather(&self.settings);
            }
        }
        // Lembretes que venceram com o PC dormindo aparecem agora.
        self.check_reminders();
        self.schedule_reminders();
        self.redraw_everything();
    }

    /// Teste de estresse: repete o que mais dá problema (monitores mudando em rajada, ilha pulando
    /// de monitor, placa de vídeo sumindo e PC acordando) e no fim confere se tudo continua de pé
    /// e se nada ficou acumulado. Não mexe nas janelas nem nos ícones da pessoa.
    fn stress_step(&mut self) {
        const STEPS: usize = 48;
        /// Compara o consumo depois de cada caso ter rodado algumas vezes: o Windows carrega uma
        /// vez só coisas dele (~40 objetos GDI). Daí em diante, três ciclos sem crescer.
        const WARM: usize = 30;
        let Some(mut s) = self.stress.take() else { return };
        // Esperando uma tentativa de voltar: o próximo passo é quando ela terminar.
        if self.gfx_lost.is_some() {
            self.stress = Some(s);
            return;
        }
        let i = s.step;
        s.step += 1;
        if i == WARM || i == STEPS {
            let now = crate::sys::resources();
            let ram = process_stats::memory().private_commit as f64 / 1048576.0;
            log::info!("estresse: passo {i}: {} identificadores, {} GDI, {} USER, {ram:.1} MB reservados", now.0, now.1, now.2);
            if i == WARM {
                s.handles = Some((now.0, now.1, now.2, ram));
            } else {
                let a = s.handles.unwrap_or((now.0, now.1, now.2, ram));
                let alive = self.gfx.is_some() && self.dock.is_some() == s.dock && self.topbar.is_some() == s.bar;
                let steady = now.0 <= a.0 + 15 && now.1 <= a.1 + 4 && now.2 <= a.2 + 4 && ram <= a.3 + 10.0;
                log::info!("estresse: {} (dock e barra de pé: {alive}; sem acúmulo: {steady}; pior passo {} ms)", if alive && steady { "PASSOU" } else { "FALHOU" }, s.worst_ms);
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_STRESS);
                }
                return;
            }
        }
        let fail = s.fail_next;
        let home = s.home;
        self.stress = Some(s);
        let t0 = Instant::now();
        match i % 6 {
            0 => {
                for _ in 0..6 {
                    unsafe {
                        let _ = PostMessageW(Some(self.hwnd), WM_DISPLAYCHANGE, WPARAM(32), LPARAM(0));
                    }
                }
            }
            1 => self.display_settled(),
            2 => {
                let all = sys::monitors();
                self.move_to_monitor(all[(i / 6) % all.len().max(1)]);
            }
            3 => self.graphics_lost(),
            4 => {
                // Duas falhas seguidas antes de voltar.
                if let Some(s) = &mut self.stress {
                    s.fail_next = fail + 2;
                }
                self.graphics_lost();
            }
            _ => {
                self.gfx_resets.clear();
                self.move_to_monitor(home);
                self.on_resumed();
            }
        }
        let took = t0.elapsed().as_millis();
        if let Some(s) = &mut self.stress {
            s.worst_ms = s.worst_ms.max(took);
        }
        log::info!("estresse: passo {i} em {took} ms ({} GDI)", crate::sys::resources().1);
    }

    fn init_graphics_inner(&mut self) -> windows_core::Result<()> {
        // A barra superior usa a placa de vídeo da ilha: é refeita junto.
        let had_bar = self.topbar.is_some();
        if let Some(mut b) = self.topbar.take() {
            b.destroy();
        }
        self.capture = None;
        self.gfx = None;
        self.hmon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut rc = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut rc)? };
        self.win_rect = rc;
        if let Some(s) = self.stress.as_mut().filter(|s| s.fail_next > 0) {
            s.fail_next -= 1;
            return Err(DXGI_ERROR_DEVICE_REMOVED.into());
        }
        let gpu = Gpu::for_monitor(self.hmon)?;
        let surface = Surface::new(&gpu, self.hwnd, (rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32)?;
        let glass = GlassRenderer::new(&gpu)?;
        let brush = unsafe { gpu.d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)? };
        let fonts = Fonts::new(&gpu.dwrite, self.scale)?;
        if let Some(d) = &mut self.dock {
            // Com um dock em cada monitor, ninguém sai do lugar.
            if d.hmon != self.hmon && self.extra_docks.is_empty() {
                d.hmon = self.hmon;
                d.place();
            }
            if let Err(e) = d.init_graphics(&gpu) {
                log::warn!("dock: falha na parte gráfica ({e})");
                d.destroy();
                self.dock = None;
            }
        }
        self.extra_docks.retain_mut(|d| match d.init_graphics(&gpu) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("dock do monitor {}: falha na parte gráfica ({e})", d.slot);
                d.destroy();
                false
            }
        });
        self.gfx = Some(Gfx { gpu, surface, glass, brush, fonts, art: None, art_prev: None, notice_icons: Vec::new() });
        if had_bar {
            if let Some(t) = &mut self.tray {
                t.reset_bitmaps();
            }
            self.start_topbar();
        }
        self.region = None;
        self.update_capture();
        self.bg_dirty = true;
        self.dirty = true;
        Ok(())
    }

    fn update_capture(&mut self) {
        let want = self.capture_wanted();
        let have = self.capture.as_ref().map(|c| c.kind());
        if want && have == Some(self.backend) {
            return;
        }
        self.capture = None;
        if !want {
            if let Some(g) = &mut self.gfx {
                g.glass.release_background();
            }
            return;
        }
        let Some(g) = &self.gfx else { return };
        match Capture::start(self.backend, &g.gpu, self.hmon, self.hwnd) {
            Ok(c) => {
                self.regions.clear();
                self.capture = Some(c);
                self.capture_tries = 0;
                self.sync_regions();
            }
            Err(e) => {
                let wait = RETRY_SECS[self.capture_tries.min(RETRY_SECS.len() - 1)];
                self.capture_tries += 1;
                // Tela bloqueada por horas: não enche o registro com a mesma linha.
                if self.capture_tries <= 3 {
                    log::warn!("captura {} falhou: {e}; usando vidro estático e tentando de novo em {wait} s", self.backend.label());
                }
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_CAPTURE_RETRY, wait * 1000, None);
                }
            }
        }
        self.bg_dirty = true;
        self.dirty = true;
    }

    fn next_action(&mut self, now: Instant) -> Action {
        let island = if self.visible() && self.gfx.is_some() {
            self.island_action(now)
        } else if self.user_hidden && !self.hidden_fullscreen && self.gfx.is_some() {
            self.hidden_island_action(now)
        } else {
            Action::Idle
        };
        let min = Duration::from_millis(self.quality.min_capture_interval_ms());
        let live = self.capture.is_some();
        let dock_live = live && crate::appearance::live_glass(crate::appearance::Surface::Dock);
        let dock = match (&mut self.dock, &self.gfx) {
            (Some(d), Some(_)) => d.next_wake(now, min, dock_live),
            _ => None,
        };
        let bar = match (&mut self.topbar, &self.gfx) {
            (Some(b), Some(_)) => b.next_wake(now, min, live, self.prod.as_ref()),
            _ => None,
        };
        let extra = self.extra_wakes(now, min, dock_live);
        let fall = self.fall_wake(now);
        self.want_fall = self.fall.is_some() && fall.is_some_and(|t| t <= now);
        self.want_island = matches!(island, Action::Render);
        self.want_dock = dock.is_some_and(|t| t <= now);
        self.want_bar = bar.is_some_and(|t| t <= now);
        let switch_now = self.switcher.as_ref().is_some_and(|s| s.dirty && s.show_at().is_none_or(|t| t <= now));
        if crate::hoverfx::busy() {
            crate::preferences::invalidate();
            if let Some(l) = self.launcher.as_mut() {
                l.dirty = true;
            }
            // Mouse em cima da ilha: o realce que acende/apaga também precisa de quadros.
            if self.cursor.is_some() && self.visible() && self.gfx.is_some() {
                self.dirty = true;
                self.want_island = true;
            }
        }
        if self.extra_due.contains(&true) || self.want_fall || crate::genie::busy() || crate::overview::dirty() || crate::dockcard::dirty() {
            return Action::Render;
        }
        if self.want_island || self.want_dock || self.want_bar || self.launcher.as_ref().is_some_and(|l| l.dirty) || switch_now || crate::preferences::dirty() || crate::convwheel::dirty() || crate::assistant::dirty() || crate::quicklook::dirty() || crate::welcome::dirty() || crate::miniplayer::dirty() || crate::explorer::dirty() {
            return Action::Render;
        }
        let mut ms = match island {
            Action::WaitMs(ms) => Some(ms),
            _ => None,
        };
        // Janelas sumindo: acorda quando a animação de saída acaba, para destruí-las.
        if let Some(t) = crate::fadeout::tick(now) {
            let d = t.saturating_duration_since(now).as_millis().clamp(1, 1000) as u32;
            ms = Some(ms.map_or(d, |m| m.min(d)));
        }
        if let Some(t) = self.switcher.as_ref().and_then(|s| s.show_at()) {
            let d = t.saturating_duration_since(now).as_millis().clamp(1, 1000) as u32;
            ms = Some(ms.map_or(d, |m| m.min(d)));
        }
        for t in [dock, bar, fall, crate::genie::wake()].into_iter().chain(extra).flatten() {
            let d = t.saturating_duration_since(now).as_millis().clamp(1, u32::MAX as u128) as u32;
            ms = Some(ms.map_or(d, |m| m.min(d)));
        }
        ms.map(Action::WaitMs).unwrap_or(Action::Idle)
    }

    /// Pomodoro ou temporizador que acabou: avisa (com a ilha à mostra ou escondida).
    fn finish_timers(&mut self, now: Instant) {
        if self.pomo_timer {
            if let Some(ended) = self.prod.as_mut().and_then(|p| p.pomo.check(now)) {
                let p = &self.prod.as_ref().unwrap().pomo;
                let (next, minutes) = (p.phase.label(), (p.total().as_secs() / 60) as u32);
                log::info!("pomodoro: {} terminou, começa {next}", ended.label());
                self.island.show_popup(Popup::Pomodoro { ended: ended.label(), next, minutes }, now);
                unsafe {
                    let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONASTERISK);
                }
                self.sync_pomodoro();
                self.raise();
            }
        }
        if !self.pomo_timer && self.island.timer.is_some_and(|(end, _)| now >= end) {
            self.island.timer = None;
            self.sync_desktop_info();
            log::info!("temporizador de {} min terminou", self.timer_minutes);
            self.island.show_popup(Popup::TimerDone { minutes: self.timer_minutes }, now);
            unsafe {
                let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONASTERISK);
            }
            self.raise();
        }
    }

    fn island_action(&mut self, now: Instant) -> Action {
        self.finish_timers(now);
        if self.island.update(now) {
            self.dirty = true;
            self.on_kind_maybe_changed();
        }
        self.sync_media_keys();
        if self.dirty || self.island.is_animating() || self.art_changed.is_some() {
            return Action::Render;
        }
        let mut wait: Option<Instant> = self.island.next_deadline();
        // Temporizador visível: redesenha quando o segundo mostrado muda.
        if matches!(self.island.kind, Kind::Compact | Kind::Expanded) {
            if let Some(left) = self.island.timer_left(now) {
                let frac = left.as_secs_f64().fract();
                let t = now + Duration::from_secs_f64(if frac < 0.002 { 1.0 } else { frac }) + Duration::from_millis(2);
                wait = Some(wait.map_or(t, |w| w.min(t)));
            }
        }
        // Ilha aberta com música tocando: o tempo e a barra andam de segundo em segundo.
        if self.island.kind == Kind::Expanded && self.island.has_media {
            if let Some(info) = self.media_info.as_ref().filter(|i| i.playing && i.duration.as_secs() > 0) {
                let frac = info.position_now().as_secs_f64().fract();
                let t = now + Duration::from_secs_f64((1.0 - frac).max(0.05)) + Duration::from_millis(5);
                wait = Some(wait.map_or(t, |w| w.min(t)));
            }
        }
        // Barrinhas dançando: ~24 quadros por segundo só enquanto a música toca na pílula.
        if self.bars_live() || self.wave_live() {
            let t = self.last_frame + anim_interval();
            if now >= t {
                return Action::Render;
            }
            wait = Some(wait.map_or(t, |w| w.min(t)));
        }
        // Acorda só quando a letra troca de linha (nada de quadros por segundo).
        if matches!(self.island.kind, Kind::Compact | Kind::Expanded) {
            if let Some((_, Some(d))) = self.lyric_now() {
                let t = now + d + Duration::from_millis(15);
                wait = Some(wait.map_or(t, |w| w.min(t)));
            }
        }
        if let (Some(t), Some(_)) = (self.settle_at, &self.capture) {
            if now >= t {
                return Action::Render;
            }
            wait = Some(wait.map_or(t, |w| w.min(t)));
        }
        if self.bg_dirty && self.capture.is_some() {
            let min = Duration::from_millis(self.quality.min_capture_interval_ms());
            let since = now.duration_since(self.last_bg_update);
            if since >= min {
                return Action::Render;
            }
            let t = now + (min - since);
            wait = Some(wait.map_or(t, |w| w.min(t)));
        }
        match wait {
            Some(t) if t > now => Action::WaitMs((t - now).as_millis().clamp(1, u32::MAX as u128) as u32),
            Some(_) => Action::WaitMs(1),
            None => Action::Idle,
        }
    }

    /// Pula para um ponto da música (0..1 da duração) e mostra já, sem esperar o player.
    fn seek_to_frac(&mut self, frac: f32) {
        let now = Instant::now();
        if let (Some(info), Some(m)) = (&mut self.media_info, &self.media) {
            if info.duration.as_secs() > 0 {
                let to = info.duration.mul_f32(frac.clamp(0.0, 1.0));
                log::info!("música: pulando para {}s", to.as_secs());
                m.send(Command::Seek(to));
                info.position = to;
                info.position_at = Some(now);
                self.shown_pos = Some((to.as_secs_f32(), now));
            }
        }
        self.dirty = true;
    }

    /// Avança a posição mostrada junto com a música e corrige aos poucos a diferença para a
    /// do Windows (que às vezes chega atrasada e fazia o tracinho saltar). Saltos grandes
    /// (o usuário pulou para outro ponto, trocou de música) vão direto.
    fn update_shown_pos(&mut self, now: Instant, dt: f32) {
        let Some(info) = self.media_info.as_ref().filter(|i| i.duration.as_secs() > 0) else {
            self.shown_pos = None;
            return;
        };
        if let Some(f) = self.seek_drag {
            self.shown_pos = Some((info.duration.as_secs_f32() * f, now));
            return;
        }
        let target = info.position_now().as_secs_f32();
        let next = match self.shown_pos {
            Some((p, at)) if info.playing && now.duration_since(at) < Duration::from_millis(400) => {
                let p = p + dt;
                if (target - p).abs() > 1.5 || crate::appearance::reduced_motion() {
                    target
                } else {
                    p + (target - p) * (1.0 - (-dt * 6.0).exp())
                }
            }
            _ => target,
        };
        self.shown_pos = Some((next.clamp(0.0, info.duration.as_secs_f32()), now));
    }

    /// A onda do progresso (ilha aberta, música tocando) está andando agora?
    fn wave_live(&self) -> bool {
        !crate::appearance::reduced_motion()
            && self.island.kind == Kind::Expanded
            && self.island.has_media
            && self.media_info.as_ref().is_some_and(|i| i.playing && i.duration.as_secs() > 0)
    }

    /// As barrinhas estão animando agora?
    fn bars_live(&self) -> bool {
        self.bars_on
            && !crate::appearance::reduced_motion()
            && matches!(self.island.kind, Kind::Compact | Kind::Expanded)
            && self.island.has_media
            && self.media_info.as_ref().is_some_and(|i| i.playing)
    }

    /// Avança as barrinhas a partir do pico do som (sobe rápido, desce devagar).
    fn update_levels(&mut self, dt: f32) {
        if !self.bars_live() {
            self.levels = [0.0; 3];
            return;
        }
        // Força do som agora (sem medidor do Windows: uma força média fixa).
        let p = match &self.volume {
            Some(v) => {
                let vol = v.get().map(|(l, m)| if m { 0.0 } else { l }).unwrap_or(1.0).max(0.05);
                (v.peak() / vol).clamp(0.0, 1.0).sqrt()
            }
            None => 0.6,
        };
        let t = self.start.elapsed().as_secs_f32();
        // Onda que anda da esquerda para a direita pelas três barrinhas (sempre ondula
        // tocando, até com som baixo); o som deixa a onda mais alta.
        let energy = 0.45 + 0.55 * p;
        let shape: [f32; 3] = std::array::from_fn(|i| {
            let wave = 0.5 + 0.5 * (t * 5.2 - i as f32 * 1.15).sin();
            let jitter = 0.85 + 0.15 * (t * (7.3 + i as f32 * 2.1) + i as f32).sin();
            wave * jitter
        });
        for (l, k) in self.levels.iter_mut().zip(shape) {
            let target = 0.2 + 0.8 * energy * k;
            // Mesma suavidade em qualquer ritmo de quadros (os números valiam para 24 q/s).
            let rate: f32 = if target > *l { 0.55 } else { 0.18 };
            let k = 1.0 - (1.0 - rate).powf(dt * 24.0);
            *l += (target - *l) * k;
        }
    }

    /// Liga o relógio de 1 s só enquanto a ilha aberta mostra a hora.
    fn on_kind_maybe_changed(&mut self) {
        crate::sounds::island_state(self.island.kind == Kind::Expanded);
        if self.island.kind != Kind::Expanded && self.note_edit.is_some() {
            self.finish_note();
        }
        log::debug!("ilha: {:?} alvo {}x{}", self.island.kind, self.island.w.target, self.island.h.target);
        unsafe {
            if self.island.kind == Kind::Expanded {
                let _ = SetTimer(Some(self.hwnd), TIMER_CLOCK, 1000, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_CLOCK);
            }
        }
    }

    fn frame(&mut self) {
        let now = Instant::now();
        let dt = crate::frameclock::dt(&mut self.last_frame, now);
        if self.settle_at.is_some_and(|t| now >= t) {
            self.settle_at = None;
            self.settle_frame = true;
            self.bg_dirty = true;
        }
        if crate::appearance::reduced_motion() {
            self.island.w.snap(self.island.w.target);
            self.island.h.snap(self.island.h.target);
            self.island.fade.snap(1.0);
        } else {
            self.island.step(dt);
        }
        self.update_levels(dt);
        self.update_shown_pos(now, dt);
        if self.wave_live() {
            self.wave_phase = (self.wave_phase + dt * 5.0) % (std::f32::consts::TAU * 64.0);
        }
        if let Err(e) = self.render() {
            self.on_draw_error("ilha", &e);
        }
        self.dirty = false;
    }

    fn win_size(&self) -> (f32, f32) {
        ((self.win_rect.right - self.win_rect.left) as f32, (self.win_rect.bottom - self.win_rect.top) as f32)
    }

    /// A região da janela acompanha a forma: fora dela os cliques passam adiante.
    fn apply_region(&mut self, shape: ShapeRect, radius_px: f32) {
        let key = (shape.x as i32, shape.y as i32, shape.w as i32, shape.h as i32, radius_px as i32);
        if self.region == Some(key) {
            return;
        }
        self.region = Some(key);
        unsafe {
            let d = (radius_px * 2.0).round() as i32;
            // Uns pixels por fora do vidro: o recorte do Windows é serrilhado e cortaria a
            // borda suave e o filete de luz.
            let m = (2.0 * self.scale).ceil() as i32;
            let rgn = CreateRoundRectRgn(key.0 - m, key.1 - m, key.0 + key.2 + m + 2, key.1 + key.3 + m + 2, d + 2 * m, d + 2 * m);
            SetWindowRgn(self.hwnd, Some(rgn), false);
        }
    }

    fn render(&mut self) -> windows_core::Result<()> {
        let live = self.live();
        let quality = self.effective_quality();
        let (w, _h) = self.win_size();
        let shape = self.island.shape(w, self.scale);
        let visible = self.island.visible(w, self.scale);
        self.params.corner_radius = self.island.corner_radius();
        let radius_px = self.params.corner_radius * self.scale;
        self.apply_region(shape, radius_px);
        let line: Option<String> = self.lyric_now().map(|(l, _)| l.to_string());
        let next_line: Option<String> = self.lyric_next();
        // Vidro levemente tingido com a cor da capa enquanto mostra a música.
        let base = island_params().tint;
        let accent = self.media_art.as_ref().map(|a| a.accent);
        self.params.tint = match accent {
            Some(a) if self.island.has_media && matches!(self.island.kind, Kind::Compact | Kind::Expanded) => {
                let k = 0.22;
                [base[0] + (a[0] * 0.5 - base[0]) * k, base[1] + (a[1] * 0.5 - base[1]) * k, base[2] + (a[2] * 0.5 - base[2]) * k, base[3]]
            }
            _ => base,
        };
        let now = Instant::now();
        let levels = self.bars_live().then_some(self.levels);
        // Tracinho das abas: vai deslizando até a aba mostrada.
        match (self.island.kind == Kind::Expanded && !self.island.agents_panel).then(|| draw::tab_center(&self.island, visible, self.scale)).flatten() {
            Some(cx) => {
                if self.island.tab_ind.value <= 0.0 || crate::appearance::reduced_motion() {
                    self.island.tab_ind.value = cx;
                    self.island.tab_ind.velocity = 0.0;
                }
                self.island.tab_ind.target = cx;
            }
            None => {
                self.island.tab_ind.value = 0.0;
                self.island.tab_ind.target = 0.0;
            }
        }
        let vol_now = if self.island.kind == Kind::Expanded { self.volume.as_ref().and_then(|v| v.get()) } else { None };
        let list = if self.island.kind == Kind::Expanded { self.tab_list() } else { Vec::new() };
        if self.island.tab_rows != list.len() {
            self.island.tab_rows = list.len();
            self.dirty = true;
        }
        let note_count = self.note_matches().len();
        let sleep_label = self.sleep_label();
        let Some(g) = self.gfx.as_mut() else { return Ok(()) };

        if live && self.bg_dirty {
            if let Some(cap) = &self.capture {
                if let Some((srv, mapping)) = cap.mirror() {
                    let mon = mapping.monitor;
                    let r = self.win_rect;
                    let region = RECT {
                        left: r.left.max(mon.left),
                        top: r.top.max(mon.top),
                        right: r.right.min(mon.right),
                        bottom: r.bottom.min(mon.bottom),
                    };
                    if region.right > region.left && region.bottom > region.top {
                        g.glass.update_background(&g.gpu, &srv, &mapping, region, quality)?;
                        self.bg_updates += 1;
                    }
                    self.bg_dirty = false;
                    self.last_bg_update = Instant::now();
                }
            }
        }

        // Capa nova → bitmap novo (só quando muda de música).
        let art_key = self.media_art.as_ref().map(|a| Arc::as_ptr(a) as usize);
        if g.art.as_ref().map(|(k, _, _)| *k) != art_key {
            // A capa que sai fica um instante: a nova entra por cima, girando de leve.
            g.art_prev = g.art.take().map(|(_, b, a)| (b, a));
            self.art_changed = Some(Instant::now());
            self.accent_from = self.accent_shown;
            if let (Some(a), Some(k)) = (&self.media_art, art_key) {
                watchdog::busy(watchdog::Ui::Cover);
                match unsafe { create_bitmap(&g.gpu, a) } {
                    Ok(b) => g.art = Some((k, b, unsafe { create_ambient(&g.gpu, a) }.ok())),
                    Err(e) => log::warn!("capa: não deu para criar o bitmap: {e}"),
                }
            }
        }

        let cursor = if self.island.kind == Kind::Expanded { self.cursor } else { None };
        let mut params = crate::appearance::rendered(self.params);
        let light = !live && crate::lightglass::on() && crate::appearance::live_glass(crate::appearance::Surface::Island);
        if self.island_light.update(self.hwnd, light, &[shape], radius_px, 0.0) {
            crate::lightglass::tint(&mut params);
        }
        g.glass.composite(
            &g.gpu,
            g.surface.rtv(),
            g.surface.width,
            g.surface.height,
            (self.win_rect.left, self.win_rect.top),
            shape,
            cursor,
            &params,
            live,
            self.scale,
        );

        let d2d = &g.gpu.d2d;
        unsafe {
            d2d.SetTarget(g.surface.d2d_target());
            d2d.BeginDraw();
            d2d.PushAxisAlignedClip(
                &draw::rect(visible.x, visible.y, visible.w, visible.h),
                windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
            let ctx = draw::Ctx {
                d2d,
                brush: &g.brush,
                fonts: &g.fonts,
                scale: self.scale,
                alpha: self.island.content_alpha(),
            };
            let art_t = self.art_changed.map_or(1.0, |t| (t.elapsed().as_secs_f32() / ART_FADE.as_secs_f32()).min(1.0));
            let target = self.media_art.as_ref().map(|a| a.accent).unwrap_or([0.85, 0.85, 0.9]);
            let k = draw::ease_out(art_t);
            let accent_now = [0, 1, 2].map(|i| self.accent_from[i] + (target[i] - self.accent_from[i]) * k);
            self.accent_shown = accent_now;
            if art_t >= 1.0 && self.art_changed.is_some() {
                self.art_changed = None;
                g.art_prev = None;
            }
            let player_dots: Vec<(bool, bool)> = self.players.iter().map(|p| (p.current, p.playing)).collect();
            let app_mode = self.settings.get_bool("player_volume_app", false);
            let app_name = self.media_info.as_ref().map(|i| i.source.clone()).unwrap_or_default();
            let headphone = self.volume.as_ref().and_then(|v| v.device()).is_some_and(|d| {
                let n = d.name.to_lowercase();
                d.wireless || ["fone", "headphone", "headset", "earbud", "buds", "airpods", "auricular", "casque", "cuffie", "наушник", "ヘッド", "耳机"].iter().any(|w| n.contains(w))
            });
            let view = self.media_info.as_ref().map(|info| draw::MediaView {
                art_prev: g.art_prev.as_ref().map(|(b, _)| b),
                ambient_prev: g.art_prev.as_ref().and_then(|(_, a)| a.as_ref()),
                art_t,
                players: &player_dots,
                sleep: sleep_label.clone(),
                app_vol: self.player_vol.as_ref().map(|(_, lv, mt)| (app_name.as_str(), *lv, *mt, app_mode)),
                headphone,
                wave_phase: self.wave_phase,
                shown_pos: self.shown_pos.map(|(p, _)| Duration::from_secs_f32(p)),
                scrubbing: self.seek_drag.is_some(),
                mini: crate::miniplayer::is_open(),
                line: line.as_deref(),
                next_line: next_line.as_deref(),
                levels,
                volume: vol_now,
                info,
                art: g.art.as_ref().map(|(_, b, _)| b),
                ambient: g.art.as_ref().and_then(|(_, _, a)| a.as_ref()),
                art_px: self.media_art.as_ref().map(|a| a.width as f32).unwrap_or(1.0),
                accent: accent_now,
            });
            let extra = draw::Extra { now, agents: self.agents.list(), cursor: self.cursor, list: &list, volume: vol_now, brightness: self.brightness, glass: (shape, self.params.corner_radius * self.scale), icons: &g.notice_icons };
            // Conteúdo novo entra subindo um pouquinho enquanto aparece.
            let mut inner = visible;
            if !crate::appearance::reduced_motion() {
                inner.y += (1.0 - ctx.alpha) * 5.0 * self.scale;
            }
            draw::content(&ctx, &self.island, view.as_ref(), &extra, inner);
            if self.island.kind == Kind::Expanded && !self.island.agents_panel && self.island.view() == crate::island::Tab::Notes && self.prod.is_some() {
                let editing = match (&mut self.note_query, &mut self.note_edit) {
                    (Some(q), _) => Some(q),
                    (None, e) => e.as_mut(),
                };
                if let Some(ed) = editing {
                    let (bx, _) = draw::notes_layout(draw::body(inner, self.scale), self.scale);
                    let s = self.scale;
                    let dip = draw::rect(bx.left / s, bx.top / s, (bx.right - bx.left) / s, (bx.bottom - bx.top) / s);
                    let hover = self.cursor.is_some_and(|(x, y)| draw::hit(&bx, x, y));
                    ed.draw(&ctx, &g.gpu.dwrite, &g.fonts.body, dip, self.note_focus, hover);
                }
                // Barrinha de rolagem da lista de notas (só quando há mais notas do que cabem).
                {
                    let others = note_count;
                    let rows = crate::island::NOTE_ROWS;
                    if others > rows {
                        let (_, below) = draw::notes_layout(draw::body(inner, self.scale), self.scale);
                        let s = self.scale;
                        let top = below.y + (6.0 + crate::island::LIST_ROW) * s;
                        let h = rows as f32 * crate::island::LIST_ROW * s - 8.0 * s;
                        let thumb = (h * rows as f32 / others as f32).max(14.0 * s);
                        let max = (others - rows) as f32;
                        let y = top + (h - thumb) * (self.note_scroll as f32 / max).min(1.0);
                        let x = below.x + below.w - 6.0 * s;
                        ctx.white(0.10);
                        ctx.fill_round(draw::rect(x, top, 3.0 * s, h), 1.5 * s);
                        ctx.white(0.45);
                        ctx.fill_round(draw::rect(x, y, 3.0 * s, thumb), 1.5 * s);
                    }
                }
            }
            d2d.PopAxisAlignedClip();
            let end = d2d.EndDraw(None, None);
            d2d.SetTarget(None);
            end?;
        }

        g.surface.present()?;
        self.frames += 1;
        if let Some(c) = &self.capture {
            c.note_present();
            if self.settle_frame {
                self.settle_frame = false;
            } else {
                self.settle_at = Some(Instant::now() + Duration::from_millis(250));
            }
        }
        if self.first_frame_ms.is_none() {
            let ms = self.start.elapsed().as_millis();
            self.first_frame_ms = Some(ms);
            log::info!("primeiro quadro na tela em {ms} ms desde o início");
            // Ao abrir sobra memória de montar tudo (ícones da bandeja, das IAs, fontes): devolve
            // ao Windows uns segundos depois, sem esperar alguém abrir e fechar um menu.
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_TRIM, 12_000, None);
            }
            let dir = vitral_core::paths::data_dir();
            crate::health::record_start(&dir, ms);
            if self.settings.get_bool("grupos_vidro", true) && !self.safe_mode && crate::deskicons::icons_visible() {
                crate::fences::show(&crate::fences::load(), !crate::appearance::light());
            }
            if !self.safe_mode {
                crate::stickies::restore();
                crate::vgroups::show_all();
                let days = self.settings.get("temporaria_dias").and_then(|d| d.parse().ok()).unwrap_or(7u64);
                crate::deskgroups::maybe_clean(&self.settings.get("pasta_temporaria").unwrap_or_default(), days);
            }
            let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
            crate::health::daily_backup(&dir, &format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay));
            self.health_cpu.sample();
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_HEALTH, crate::health::SAMPLE_SECS * 1000, None);
            }
        }
        Ok(())
    }

    fn set_visible_state(&mut self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if self.visible() { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        self.update_capture();
        self.dirty = true;
    }

    /// Volta a ficar por cima de tudo (avisos do Windows às vezes passam na frente).
    fn raise(&self) {
        if let Some(t) = &self.tray {
            t.reassert();
        }
        if let Some(b) = &self.topbar {
            b.raise();
        }
        for d in self.dock.iter().chain(&self.extra_docks) {
            d.raise();
        }
        if self.visible() && !self.menu_open {
            unsafe {
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER);
            }
        }
    }

    fn check_fullscreen(&mut self) {
        watchdog::busy(watchdog::Ui::Fullscreen);
        if crate::browser::is_foreground() {
            self.update_game_overlay();
            return;
        }
        let fs = sys::is_fullscreen_on(self.hmon, self.hwnd);
        let game = fs && sys::is_game_fullscreen();
        crate::keyhook::set_paused(game);
        if let Some(d) = &mut self.dock {
            d.set_fullscreen(fs, game);
        }
        for d in &mut self.extra_docks {
            // Cada dock extra cuida só da tela dele.
            d.set_fullscreen(sys::foreground_fullscreen_on(d.home(), d.hwnd).is_some(), game);
        }
        if let Some(b) = &mut self.topbar {
            // Sempre igual à ilha (não faz nada se já estiver certo).
            b.set_fullscreen(fs);
        }
        if fs != self.hidden_fullscreen {
            if fs {
                log::info!("tela cheia detectada: escondendo a ilha ({})", sys::fullscreen_reason(self.hmon, self.hwnd));
            } else {
                log::info!("tela cheia terminou: mostrando a ilha");
            }
            self.hidden_fullscreen = fs;
            self.set_visible_state();
        }
        let want = (fs && self.settings.get_bool("modo_jogo", true)) || self.flow_fx.game;
        if want != self.game_mode {
            self.set_game_mode(want);
        }
        self.flow_game(game);
        self.update_game_overlay();
    }

    fn toggle_browser(&self) {
        if let Err(error) = crate::browser::toggle(self.hwnd, self.print_visible) {
            log::warn!("navegador rápido: não deu para abrir a janela: {error}");
        }
    }

    /// Liga o servidor do celular (se ainda não estiver ligado). Devolve se está ligado.
    fn start_phone(&mut self) -> bool {
        if self.phone.is_some() {
            return true;
        }
        let port = self.settings.get("celular_porta").and_then(|p| p.parse().ok()).unwrap_or(crate::phone::DEFAULT_PORT);
        match crate::phone::Phone::start(self.hwnd, crate::phone::load_or_create_secret(), port) {
            Ok(p) => {
                self.phone = Some(p);
                true
            }
            Err(e) => {
                log::warn!("celular: não deu para abrir a porta {port}: {e}");
                let msg = HSTRING::from(format!("Não deu para ligar o celular: a porta {port} está ocupada ou bloqueada.\n\n{e}"));
                unsafe {
                    let _ = MessageBoxW(Some(self.hwnd), &msg, w!("VitralNT"), MB_OK | MB_ICONWARNING);
                }
                false
            }
        }
    }

    fn stop_phone(&mut self) {
        crate::phone::window::close();
        self.phone = None;
        self.trim_memory();
    }

    /// Liga o celular e mostra o QR Code.
    fn pair_phone(&mut self) {
        if !self.start_phone() {
            return;
        }
        self.settings.set_bool("celular", true);
        self.save_settings();
        if let Some(p) = &self.phone {
            crate::phone::window::show(self.hwnd, &p.url, p.public_url(), self.print_visible);
        }
        self.sync_preferences();
    }

    fn desktop_config(&self) -> vitral_desktop::Config {
        use vitral_desktop::Mode;
        let mode = match self.settings.get("papel_de_parede") {
            Some("video") => match self.settings.get("papel_video").filter(|p| !p.is_empty()) {
                Some(p) => Mode::Video(std::path::PathBuf::from(p)),
                None => Mode::Scene(vitral_desktop::Scene::Aurora),
            },
            Some(key) => vitral_desktop::Scene::from_key(key).map_or(Mode::Windows, Mode::Scene),
            None => Mode::Windows,
        };
        // Economia do Flow: papel de parede do Windows (sem vídeo nem Aurora).
        let mode = if self.flow_fx.eco { Mode::Windows } else { mode };
        let items = vitral_desktop::Item::ALL
            .into_iter()
            .filter(|i| {
                let (key, default) = i.setting();
                self.settings.get_bool(key, default)
            })
            .collect();
        let cities = self
            .widget_cities()
            .into_iter()
            .filter_map(|c| crate::command::CITIES.iter().find(|x| x.0 == c).map(|x| (x.0.to_string(), x.1.to_string())))
            .collect();
        let photos = self
            .settings
            .get("widget_fotos")
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(|u| std::path::PathBuf::from(u).join("Pictures")));
        vitral_desktop::Config {
            mode,
            items,
            cities,
            photos,
            widgets: self.settings.get_bool("widgets_mesa", false),
            card: self.settings.get_bool("vidro_widgets", true),
            pause_on_battery: self.settings.get_bool("parede_pausa_bateria", true),
        }
    }

    fn desktop_info(&self) -> vitral_desktop::Info {
        let weather = self.prod.as_ref().and_then(|p| {
            let s = p.shared.lock().unwrap();
            s.weather.as_ref().map(|w| {
                let desc = vitral_core::i18n::tr(vitral_productivity::weather::describe(w.code));
                let place = s.place.split(',').next().unwrap_or("").trim();
                if place.is_empty() || place == "Sua localização" {
                    format!("{:.0}°  ·  {desc}", w.temp)
                } else {
                    format!("{:.0}°  ·  {desc}  ·  {place}", w.temp)
                }
            })
        });
        let music = self.media_info.as_ref().filter(|m| m.playing).map(|m| {
            if m.artist.is_empty() { format!("♪  {}", m.title) } else { format!("♪  {}  —  {}", m.title, m.artist) }
        });
        let now = crate::prod::now_min();
        let tr = |s: &str| vitral_core::i18n::tr(s).into_owned();
        let (reminder, tasks) = match &self.prod {
            Some(p) => {
                let next = p.store.reminders.iter().filter(|r| !r.done).min_by_key(|r| r.at);
                let reminder = next.map(|r| format!("{}  {}  ·  {}", tr("Lembrete"), tr(&vitral_productivity::time::describe(r.at, now)), r.text));
                let open: Vec<&vitral_productivity::store::Task> = p.store.tasks.iter().filter(|t| t.col < 2).collect();
                let tasks = (!open.is_empty()).then(|| {
                    let first = open.iter().find(|t| t.col == 1).or(open.first()).map(|t| t.text.as_str()).unwrap_or("");
                    format!("{}: {}  ·  {first}", tr("Tarefas"), open.len())
                });
                (reminder, tasks)
            }
            None => (None, None),
        };
        let timer = self.island.timer_left(Instant::now()).map(|left| {
            let end = now * 60 + unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wSecond as i64 + left.as_secs() as i64;
            let (h, m) = ((end / 3600).rem_euclid(24), (end / 60).rem_euclid(60));
            format!("{} {h:02}:{m:02}", tr("Temporizador até"))
        });
        let mut parts: Vec<String> = Vec::new();
        let mut ps = windows::Win32::System::Power::SYSTEM_POWER_STATUS::default();
        if unsafe { windows::Win32::System::Power::GetSystemPowerStatus(&mut ps) }.is_ok() && ps.BatteryFlag != 128 && ps.BatteryLifePercent <= 100 {
            let plug = if ps.ACLineStatus == 1 { " ⚡" } else { "" };
            parts.push(format!("{} {}%{plug}", tr("Bateria"), ps.BatteryLifePercent));
        }
        parts.extend(self.peripheral_batteries.iter().map(|(n, b)| format!("{n} {b}%")));
        let batteries = (!parts.is_empty()).then(|| parts.join("  ·  "));
        vitral_desktop::Info { weather, music, reminder, tasks, timer, batteries }
    }

    /// Cidades do relógio mundial dos widgets (até 4).
    fn widget_cities(&self) -> Vec<String> {
        let raw = self.settings.get("widget_cidades").unwrap_or("Nova York,Londres,Tóquio");
        raw.split(',').map(|c| c.trim().to_string()).filter(|c| crate::command::CITIES.iter().any(|x| x.0 == c)).take(4).collect()
    }

    /// Liga, ajusta ou desliga o módulo da área de trabalho conforme a configuração.
    fn sync_desktop(&mut self) {
        let config = self.desktop_config();
        if !config.active() || self.safe_mode {
            if self.desktop.take().is_some() {
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_TRIM, 3000, None);
                }
            }
            return;
        }
        let info = self.desktop_info();
        match &mut self.desktop {
            Some(d) => {
                d.set_config(config);
                d.set_info(info);
            }
            None => self.desktop = vitral_desktop::Desktop::start(config, info),
        }
    }

    /// Liga ou desliga as notificações na ilha.
    fn sync_toasts(&mut self) {
        let on = self.settings.get_bool("notificacoes_ilha", true) && !self.safe_mode;
        // Só na ilha: os balões e o aviso de volume do Windows saem da tela.
        let only = on && self.settings.get_bool("notificacoes_so_ilha", true);
        crate::toasts::set_hide_banners(only);
        if only != self.only_island {
            self.only_island = only;
            crate::sys::windows_volume_osd(!only);
        }
        unsafe {
            if on {
                if self.toasts.is_none() {
                    self.toasts = crate::toasts::watch(self.hwnd);
                }
                let _ = SetTimer(Some(self.hwnd), TIMER_TOASTS, 300_000, None);
            } else {
                self.toasts = None;
                let _ = KillTimer(Some(self.hwnd), TIMER_TOASTS);
            }
        }
    }

    /// App do Google fixo: centralizado, na altura que o usuário deixou, e de volta quando o X o esconde.
    fn sync_google(&mut self) {
        let on = self.settings.get_bool(crate::googlebar::KEY, crate::googlebar::DEFAULT) && !self.safe_mode;
        unsafe {
            if on {
                if self.google.is_none() {
                    self.google = crate::googlebar::watch(self.hwnd);
                }
                let _ = SetTimer(Some(self.hwnd), TIMER_GOOGLE_SCAN, 30_000, None);
                let _ = SetTimer(Some(self.hwnd), TIMER_GOOGLE, 100, None);
            } else {
                self.google = None;
                let _ = KillTimer(Some(self.hwnd), TIMER_GOOGLE_SCAN);
                let _ = KillTimer(Some(self.hwnd), TIMER_GOOGLE);
            }
        }
    }

    fn google_check(&mut self) {
        if self.google.as_ref().is_some_and(|g| !g.alive()) {
            self.google = None;
        }
        if self.google.is_none() {
            self.google = crate::googlebar::watch(self.hwnd);
        }
        let Some(g) = &mut self.google else { return };
        let saved = self.settings.get("google_topo").and_then(|t| t.trim().parse::<i32>().ok());
        if let Some(top) = g.check(saved) {
            if saved.is_none() {
                self.settings.set("google_topo", &top.to_string());
                self.save_settings();
            }
        }
    }

    fn on_toast(&mut self, wp: WPARAM, lp: LPARAM) {
        if lp.0 == 0 {
            // Mostrar e "descobrir" chegam juntos: lê uma vez só.
            let now = Instant::now();
            if self.toasts.is_some() && wp.0 != 0 && self.toast_read_at.is_none_or(|t| now.duration_since(t) > Duration::from_millis(400)) {
                self.toast_read_at = Some(now);
                crate::toasts::read_async(self.hwnd, HWND(wp.0 as *mut _));
            }
            return;
        }
        let n = unsafe { Box::from_raw(lp.0 as *mut crate::toasts::Notification) };
        if n.mic {
            if self.game_mode || self.flow_fx.quiet {
                return;
            }
            let icon = self.notice_icon(&n);
            self.island.show_popup(Popup::Notice { app: String::new(), title: crate::text::trf("{} está usando o microfone", &n.app), body: String::new(), mic: true, icon }, Instant::now());
            self.set_visible_state();
            self.dirty = true;
            return;
        }
        if self.toasts.is_none() || self.game_mode || self.flow_fx.quiet {
            return;
        }
        let key = format!("{}\n{}\n{}", n.app, n.title, n.body);
        if self.toast_last.as_ref().is_some_and(|(k, t)| *k == key && t.elapsed() < Duration::from_secs(4)) {
            return;
        }
        self.toast_last = Some((key, Instant::now()));
        let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
        log::info!("notificação: {}", if n.app.is_empty() { "(sem app)" } else { n.app.as_str() });
        let icon = self.notice_icon(&n);
        let popup = if self.flow_fx.privacy {
            // Modo privacidade: só quem mandou, sem o conteúdo.
            let app = if n.app.is_empty() { vitral_core::i18n::tr("Nova notificação").into_owned() } else { cut(&n.app, 40) };
            Popup::Notice { app: String::new(), title: app, body: String::new(), mic: false, icon }
        } else {
            Popup::Notice { app: cut(&n.app, 40), title: cut(&n.title, 80), body: cut(&n.body, 160), mic: false, icon }
        };
        self.island.show_popup(popup, Instant::now());
        self.set_visible_state();
        self.dirty = true;
    }

    /// Carrega o ícone do app do aviso e devolve a chave dele (vazia = sem ícone).
    fn notice_icon(&mut self, n: &crate::toasts::Notification) -> String {
        let (Some(app), Some(g)) = (&n.from, &mut self.gfx) else { return String::new() };
        if !g.notice_icons.iter().any(|(k, _)| *k == app.launch) {
            let px = (26.0 * self.scale).ceil() as u32;
            let Some(b) = crate::apps::load_icon(&g.gpu, app, px.max(32)) else { return String::new() };
            if g.notice_icons.len() >= 4 {
                g.notice_icons.remove(0);
            }
            g.notice_icons.push((app.launch.clone(), b));
        }
        app.launch.clone()
    }

    /// Um app começou a usar o microfone (ou parou): avisa uma vez por app.
    fn on_mic_use(&mut self, app: Option<String>, id: Option<String>) {
        let before = std::mem::replace(&mut self.mic_app, app.clone());
        let Some(app) = app.filter(|a| before.as_ref() != Some(a)) else { return };
        // Ao abrir o Vitral, quem já estava usando não é novidade.
        if self.born.elapsed() < Duration::from_secs(5) || self.opts.demo.is_some() || self.opts.quit_after.is_some() {
            return;
        }
        // Programas que ligam e desligam o microfone sem parar avisam no máximo uma vez por minuto.
        if self.mic_told.as_ref().is_some_and(|(a, t)| *a == app && t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        self.mic_told = Some((app.clone(), Instant::now()));
        if self.settings.get_bool("aviso_microfone", true) && !self.game_mode && !self.flow_fx.quiet {
            crate::toasts::mic_async(self.hwnd, app, id);
        }
    }

    fn sync_desktop_info(&mut self) {
        if self.desktop.is_some() {
            let info = self.desktop_info();
            if let Some(d) = &mut self.desktop {
                d.set_info(info);
            }
        }
    }

    fn set_phone(&mut self, on: bool) {
        self.settings.set_bool("celular", on);
        self.save_settings();
        if on {
            self.pair_phone();
        } else {
            self.stop_phone();
        }
        self.sync_preferences();
    }

    /// Chave nova: o celular pareado antes para de funcionar; mostra o QR Code novo.
    fn new_phone_key(&mut self) {
        crate::phone::new_secret();
        if self.phone.take().is_some() {
            self.pair_phone();
        }
        log::info!("celular: chave trocada");
    }

    /// Retrato do PC para o celular: música, volume, brilho, apps e janelas do dock.
    fn phone_state(&mut self) {
        use crate::phone::esc;
        let Some(p) = &self.phone else { return };
        let mut j = String::from("{\"ok\":true");
        match &self.media_info {
            Some(m) if !(m.title.is_empty() && m.artist.is_empty()) => {
                j.push_str(&format!(
                    ",\"media\":{{\"t\":{},\"a\":{},\"s\":{},\"p\":{},\"pos\":{},\"dur\":{}}}",
                    esc(&m.title),
                    esc(&m.artist),
                    esc(&m.source),
                    m.playing,
                    m.position_now().as_secs(),
                    m.duration.as_secs()
                ));
            }
            _ => j.push_str(",\"media\":null"),
        }
        if let Some((v, m)) = self.volume.as_ref().and_then(|v| v.get()) {
            j.push_str(&format!(",\"vol\":{},\"mute\":{}", (v * 100.0).round() as u32, m));
        }
        if let Some(b) = self.brightness {
            j.push_str(&format!(",\"bright\":{b}"));
        }
        self.phone_apps.clear();
        self.phone_wins.clear();
        j.push_str(",\"apps\":[");
        if let Some(d) = &self.dock {
            for (k, (name, launch, wins)) in d.phone_list().into_iter().enumerate() {
                if k > 0 {
                    j.push(',');
                }
                let ws: Vec<String> = wins.iter().map(|(h, t)| format!("[{h},{}]", esc(t))).collect();
                j.push_str(&format!("{{\"n\":{},\"w\":[{}]}}", esc(&name), ws.join(",")));
                self.phone_apps.push(launch);
                self.phone_wins.extend(wins.iter().map(|(h, _)| *h));
            }
        }
        j.push_str("],\"dock\":");
        j.push_str(if self.dock.is_some() { "true}" } else { "false}" });
        p.set_state(j);
    }

    fn phone_message(&mut self, wp: usize) {
        match wp {
            crate::phone::window::CMD_NEW_KEY => self.new_phone_key(),
            crate::phone::window::CMD_TURN_OFF => self.set_phone(false),
            _ => {}
        }
        let events = self.phone.as_ref().map(|p| p.take_events()).unwrap_or_default();
        for e in events {
            let text = match e {
                crate::phone::Event::Connected(ip, dev) => {
                    self.phone_devices.retain(|(i, _)| *i != ip);
                    self.phone_devices.push((ip, dev.clone()));
                    self.phone_devices.truncate(8);
                    crate::phone::window::set_devices(self.phone_devices.iter().map(|(i, d)| if d.is_empty() { i.to_string() } else { format!("{d} ({i})") }).collect());
                    let label = if dev.is_empty() { ip.to_string() } else { dev };
                    crate::text::trf("Conectado ({})", &label)
                }
                crate::phone::Event::Progress(id, name, permille) => {
                    let was_empty = self.island.tasks.is_empty();
                    self.phone_tasks.retain(|t| t.id != id);
                    self.phone_tasks.push(crate::activity::Task { kind: crate::activity::TaskKind::Phone, id, label: name, detail: String::new(), permille });
                    self.island.tasks = self.scan_tasks.iter().chain(self.phone_tasks.iter()).cloned().collect();
                    if was_empty {
                        self.raise();
                    }
                    self.dirty = true;
                    continue;
                }
                crate::phone::Event::WantState => {
                    self.phone_state();
                    continue;
                }
                crate::phone::Event::Launch(i) => {
                    if let Some(target) = self.phone_apps.get(i).cloned() {
                        log::info!("celular: abrindo app {i}");
                        crate::apps::launch(&target);
                    }
                    continue;
                }
                crate::phone::Event::Window(h, action) => {
                    if self.phone_wins.contains(&h) {
                        let hw = HWND(h as *mut _);
                        match action.as_str() {
                            "focus" => crate::apps::activate(hw),
                            "min" => crate::apps::minimize(hw),
                            "close" => crate::apps::close(hw),
                            _ => {}
                        }
                    }
                    continue;
                }
                crate::phone::Event::Volume(v) => {
                    if let Some(w) = &self.volume {
                        w.set(v as f32 / 100.0);
                    }
                    continue;
                }
                crate::phone::Event::Mute => {
                    if let Some(w) = &self.volume {
                        let muted = w.get().is_some_and(|(_, m)| m);
                        w.set_mute(!muted);
                    }
                    continue;
                }
                crate::phone::Event::Brightness(v) => {
                    self.brightness = Some(v);
                    flowapp::set_brightness(v as u8);
                    self.dirty = true;
                    continue;
                }
                crate::phone::Event::Power(k) => match phone_power(&k) {
                    Some(t) => t,
                    None => continue,
                },
                crate::phone::Event::Link(url) => {
                    crate::apps::launch(&url);
                    let short: String = url.split("://").nth(1).unwrap_or(&url).chars().take(48).collect();
                    crate::text::trf("Link aberto: {}", &short)
                }
                crate::phone::Event::Received(path) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    if self.phone_tasks.iter().any(|t| t.label == name) {
                        self.phone_tasks.retain(|t| t.label != name);
                        self.island.tasks = self.scan_tasks.iter().chain(self.phone_tasks.iter()).cloned().collect();
                    }
                    if let Some(d) = &mut self.search {
                        d.shelf.add(vec![path]);
                    } else {
                        crate::shelf::Shelf::load(&vitral_core::paths::data_dir()).add(vec![path]);
                    }
                    crate::text::trf("Recebido: {}", &name)
                }
            };
            self.island.show_popup(Popup::Agent { name: "Celular".into(), working: false, text }, Instant::now());
            self.dirty = true;
        }
    }

    /// Junta os pedaços livres da memória e devolve ao Windows o que ficou sem uso.
    fn trim_memory(&self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TRIM);
            if let Ok(heap) = windows::Win32::System::Memory::GetProcessHeap() {
                let _ = windows::Win32::System::Memory::HeapCompact(heap, windows::Win32::System::Memory::HEAP_FLAGS(0));
            }
            let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(windows::Win32::System::Threading::GetCurrentProcess());
        }
    }

    fn update_game_overlay(&mut self) {
        let target = if !self.safe_mode && self.settings.get_bool("faixa_fps", false) && !sys::is_game_fullscreen() {
            let foreground = unsafe { GetForegroundWindow() };
            let monitor = unsafe { MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST) };
            sys::foreground_fullscreen_on(monitor, self.hwnd).map(|hwnd| (hwnd, monitor, None)).or_else(|| self.pinned_game_target(foreground))
        } else {
            None
        };
        let want_timer = target.is_some() || self.game_overlay_pin.is_some();
        if want_timer != self.game_overlay_timer {
            unsafe {
                if want_timer {
                    self.game_overlay_timer = SetTimer(Some(self.hwnd), TIMER_GAME_OVERLAY, 1000, None) != 0;
                } else {
                    let _ = KillTimer(Some(self.hwnd), TIMER_GAME_OVERLAY);
                    self.game_overlay_timer = false;
                }
            }
        }
        self.game_overlay.update(target, self.print_visible);
    }

    /// O jogo em janela escolhido, se ele estiver na frente: a faixa vai no canto da área útil dele.
    fn pinned_game_target(&mut self, foreground: HWND) -> Option<(HWND, HMONITOR, Option<RECT>)> {
        let pin = self.game_overlay_pin?;
        unsafe {
            if !IsWindow(Some(pin)).as_bool() {
                self.game_overlay_pin = None;
                return None;
            }
            if foreground != pin || IsIconic(pin).as_bool() {
                return None;
            }
            let mut rc = RECT::default();
            GetClientRect(pin, &mut rc).ok()?;
            let mut tl = POINT { x: rc.left, y: rc.top };
            let mut br = POINT { x: rc.right, y: rc.bottom };
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(pin, &mut tl);
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(pin, &mut br);
            let monitor = MonitorFromWindow(pin, MONITOR_DEFAULTTONEAREST);
            Some((pin, monitor, Some(RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y })))
        }
    }

    /// Ctrl+Alt+Shift+F: liga a faixa (e, com um jogo em janela na frente, prende nela) ou desliga.
    fn toggle_game_overlay(&mut self) {
        let on = !self.settings.get_bool("faixa_fps", false);
        self.settings.set_bool("faixa_fps", on);
        self.save_settings();
        self.game_overlay_pin = None;
        if on {
            let fg = unsafe { GetForegroundWindow() };
            let monitor = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) };
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(fg, Some(&mut pid));
            }
            if !fg.is_invalid() && pid != std::process::id() && sys::foreground_fullscreen_on(monitor, self.hwnd).is_none() {
                let mut cls = [0u16; 64];
                let n = unsafe { GetClassNameW(fg, &mut cls) } as usize;
                let cls = String::from_utf16_lossy(&cls[..n]);
                if !matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                    log::info!("faixa de jogos: acompanhando a janela da frente ({cls})");
                    self.game_overlay_pin = Some(fg);
                }
            }
        }
        self.update_game_overlay();
    }

    /// Modo jogo: enquanto algo está em tela cheia, o Vitral fica com prioridade baixa,
    /// em modo de economia (EcoQoS), sem atualizar a barra e devolve a memória que puder.
    fn set_game_mode(&mut self, on: bool) {
        use windows::Win32::System::Threading::{
            BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetPriorityClass,
            SetProcessInformation,
        };
        self.game_mode = on;
        unsafe {
            let me = GetCurrentProcess();
            let _ = SetPriorityClass(me, if on { BELOW_NORMAL_PRIORITY_CLASS } else { NORMAL_PRIORITY_CLASS });
            let st = PROCESS_POWER_THROTTLING_STATE {
                Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
                ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
                StateMask: if on { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
            };
            let _ = SetProcessInformation(me, ProcessPowerThrottling, &st as *const _ as *const _, std::mem::size_of_val(&st) as u32);
            if on {
                let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(me);
            }
        }
        log::info!("modo jogo {}", if on { "ligado: VitralNT em segundo plano" } else { "desligado" });
        if !on {
            self.dirty = true;
        }
    }

    // ---------- dock e barra de tarefas ----------

    fn start_dock(&mut self) {
        if self.dock.is_some() {
            return;
        }
        let hinst: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap_or_default().into() };
        match Dock::create(hinst, self.hmon, 0, &self.settings, self.opts.prints, self.taskbar_hidden) {
            Ok(mut d) => {
                if let Some(g) = &self.gfx {
                    if let Err(e) = d.init_graphics(&g.gpu) {
                        log::warn!("dock: falha na parte gráfica: {e}");
                        d.destroy();
                        return;
                    }
                }
                self.dock = Some(d);
                self.apply_dock_keys();
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_DOCK, 700, None);
                }
                self.update_capture();
                self.sync_regions();
                self.sync_extra_docks();
            }
            Err(e) => log::warn!("não deu para criar o dock: {e}"),
        }
    }

    /// Desliga o dock. Sem dock, a barra do Windows nunca fica escondida; a escolha de
    /// escondê-la continua guardada e volta a valer quando o dock voltar.
    fn turn_off_dock(&mut self) {
        self.stop_dock();
        self.sync_taskbar();
    }

    /// Deixa a barra do Windows como você escolheu. Conferido a cada giro: nenhum caminho
    /// (dock religado, vigia, Explorer reiniciado) a deixa no estado errado para sempre.
    fn sync_taskbar(&mut self) {
        // Testes e demonstrações não mexem na barra; sem placa de vídeo, quem cuida é a recuperação.
        if self.opts.demo.is_some() || self.opts.quit_after.is_some() || self.gfx_lost.is_some() {
            return;
        }
        if self.pending_taskbar_hide {
            if vitral_shell::handoff::guard_running() {
                return;
            }
            // O vigia antigo saiu sem confirmar. O Vitral está respondendo: liga outro e segue.
            log::info!("o vigia anterior saiu; ligando outro");
            self.guard_ready = true;
            self.pending_taskbar_hide = false;
        }
        let want = bar_should_hide(self.settings.get_bool("esconder_barra", true), self.dock.is_some(), self.safe_mode, self.bar_paused);
        if want != self.taskbar_hidden {
            if want && !vitral_shell::handoff::guard_running() {
                self.guard_ready = true;
            }
            self.set_taskbar_hidden(want);
        }
    }

    fn stop_dock(&mut self) {
        if let Some(mut d) = self.dock.take() {
            log::info!("dock desligado");
            d.destroy();
            self.sync_extra_docks();
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_DOCK);
            }
            self.update_capture();
            self.sync_regions();
        }
    }

    fn dock_frame(&mut self) {
        let (Some(d), Some(g)) = (&mut self.dock, &self.gfx) else { return };
        let live = self.capture.is_some() && crate::appearance::live_glass(crate::appearance::Surface::Dock);
        let env = dock::Env { gpu: &g.gpu, capture: self.capture.as_ref(), live, quality: self.quality };
        if let Err(e) = d.frame(&env) {
            if self.on_draw_error("dock", &e) {
                return;
            }
        }
        self.sync_regions();
    }

    /// Diz à captura quais pedaços da tela importam (atrás da ilha e do dock).
    fn sync_regions(&mut self) {
        let mut r = vec![self.win_rect];
        let mut owner = vec![Owner::Island];
        for d in self.dock.iter().chain(&self.extra_docks) {
            r.push(d.body_screen());
            r.extend(d.preview_screen());
        }
        owner.resize(r.len(), Owner::Dock);
        if let Some(b) = &self.topbar {
            b.regions(&mut r);
        }
        owner.resize(r.len(), Owner::Bar);
        if let Some(l) = &self.launcher {
            r.push(l.win.rect);
        }
        owner.resize(r.len(), Owner::Launcher);
        if let Some(rc) = self.switcher.as_ref().and_then(|s| s.screen_rect()) {
            r.push(rc);
        }
        owner.resize(r.len(), Owner::Switcher);
        if let Some(rc) = crate::preferences::screen_rect() {
            r.push(rc);
        }
        owner.resize(r.len(), Owner::Prefs);
        if let Some(rc) = crate::convwheel::screen_rect() {
            r.push(rc);
        }
        owner.resize(r.len(), Owner::Conv);
        if let Some(rc) = crate::assistant::screen_rect() {
            r.push(rc);
        }
        owner.resize(r.len(), Owner::Assist);
        if let Some(rc) = crate::miniplayer::screen_rect() {
            r.push(rc);
        }
        owner.resize(r.len(), Owner::Mini);
        self.region_owner = owner;
        if r != self.regions {
            if let Some(c) = &self.capture {
                c.set_regions(&r);
            }
            self.regions = r;
        }
    }

    /// Liga o vigia (devolve a barra se o Vitral cair). Não faz nada se ele já está rodando.
    fn ensure_guard(&mut self) {
        if self.guard.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) {
            return;
        }
        // Um vigia de uma vez anterior já está de olho (ele adota o Vitral novo): não abre outro.
        if vitral_shell::handoff::guard_running() {
            return;
        }
        let Some(exe) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("vitralnt-guard.exe"))) else { return };
        match std::process::Command::new(&exe).arg("--pid").arg(std::process::id().to_string()).spawn() {
            Ok(c) => {
                log::info!("vigia ligado (pid {})", c.id());
                self.guard = Some(c);
            }
            Err(e) => log::warn!("não deu para ligar o vigia {}: {e}", exe.display()),
        }
    }

    fn set_taskbar_hidden(&mut self, hide: bool) {
        if hide && vitral_shell::handoff::should_wait_for_guard(self.opts.restart, self.guard_ready) {
            self.pending_taskbar_hide = vitral_shell::handoff::guard_running();
            if self.pending_taskbar_hide {
                log::info!("reinício em andamento: aguardando o vigia devolver a barra e confirmar este processo");
            } else {
                // Sem vigia para confirmar: tenta devolver a barra sem ativar a substituição.
                std::thread::spawn(vitral_shell::taskbar::restore);
            }
            return;
        }
        self.pending_taskbar_hide = false;
        if hide {
            // Primeiro o vigia: se algo der errado depois, ele devolve a barra.
            self.ensure_guard();
            self.hook_tray();
            // Ligar o "ocultar automaticamente" demora (o Explorer responde devagar): fora da tela.
            TASKBAR_HIDING.fetch_add(1, Ordering::Release);
            std::thread::spawn(|| {
                let ok = vitral_shell::taskbar::hide();
                TASKBAR_HIDING.fetch_sub(1, Ordering::Release);
                if ok {
                    log::info!("barra de tarefas do Windows escondida (Ctrl+Alt+Shift+F12 devolve)");
                } else {
                    log::info!("o Explorer ainda não respondeu; tento esconder a barra de novo em instantes");
                }
            });
        } else {
            self.unhook_tray();
            vitral_shell::taskbar::restore();
            log::info!("barra de tarefas do Windows devolvida");
        }
        self.taskbar_hidden = hide;
        for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
            d.taskbar_hidden = hide;
            d.place();
        }
        self.sync_regions();
    }

    /// Fica de olho nas janelas do Explorer: se a barra aparecer, esconde de novo.
    fn hook_tray(&mut self) {
        self.unhook_tray();
        unsafe {
            let Some(tray) = vitral_shell::taskbar::explorer_tray() else { return };
            let mut pid = 0u32;
            GetWindowThreadProcessId(tray, Some(&mut pid));
            let h = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_explorer_show), pid, 0, WINEVENT_OUTOFCONTEXT);
            if !h.is_invalid() {
                self.tray_hook = Some(h);
            }
        }
    }

    fn unhook_tray(&mut self) {
        if let Some(h) = self.tray_hook.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }

    /// O vigia (ou o atalho de emergência) devolveu a barra: ela fica à mostra até o
    /// Vitral abrir de novo. Para desligar de vez, use o menu do dock. (Duas falhas
    /// seguidas ao abrir ligam o modo de segurança, que também deixa a barra à mostra.)
    fn on_bar_returned(&mut self) {
        self.pending_taskbar_hide = false;
        self.bar_paused = true;
        if self.taskbar_hidden {
            self.unhook_tray();
            log::info!("a barra foi devolvida pelo vigia; fica à mostra até o VitralNT abrir de novo");
            self.taskbar_hidden = false;
            for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
                d.taskbar_hidden = false;
                d.place();
            }
        }
    }

    /// A cada 2 s: luz noturna e o modo claro/escuro que segue o sol.
    fn sun_tick(&mut self) {
        if self.night.tick(&self.settings) {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_NIGHT, 40, None);
            }
        }
        if self.settings.get("modo") == Some("sol") {
            let day = crate::sunlight::is_day(&self.settings);
            if day != crate::appearance::light_target() {
                log::info!("modo segue o sol: {}", if day { "amanheceu, modo claro" } else { "anoiteceu, modo escuro" });
                crate::appearance::refresh_look(&self.settings);
                self.redraw_everything();
                if self.settings.get_bool("sol_tema_windows", false) {
                    std::thread::spawn(move || crate::sunlight::set_windows_light(day));
                }
            }
        }
    }

    /// A barra não está escondida como deveria: o vigia a devolveu numa travada curta ou o Explorer
    /// ainda não estava pronto. Esconde de novo; depois de 6 vezes numa hora, uma tentativa a cada
    /// 2 minutos. Nunca desiste.
    fn reclaim_taskbar(&mut self) {
        let now = Instant::now();
        self.bar_reclaims.retain(|t| now.duration_since(*t) < Duration::from_secs(3600));
        // Explorer ainda abrindo (logo depois de ligar o PC) ou reiniciando: espera, sem contar.
        if vitral_shell::taskbar::explorer_tray().is_none() || !vitral_shell::taskbar::explorer_responsive() {
            return;
        }
        if self.bar_reclaims.len() >= 6 && self.bar_reclaims.last().is_some_and(|t| now.duration_since(*t) < Duration::from_secs(120)) {
            return;
        }
        self.bar_reclaims.push(now);
        log::info!("a barra do Windows não estava escondida (travada curta ou Explorer abrindo): escondendo de novo");
        self.set_taskbar_hidden(true);
    }

    fn on_dock_request(&mut self, req: dock::Request) {
        match req {
            dock::Request::None => {}
            dock::Request::ToggleTaskbar => {
                let hide = !self.taskbar_hidden;
                if hide && self.safe_mode {
                    log::warn!("modo de segurança: não escondo a barra agora");
                    return;
                }
                self.settings.set_bool("esconder_barra", hide);
                self.save_settings();
                self.bar_paused = false;
                log::info!("esconder a barra do Windows: {} (pedido seu)", if hide { "sim" } else { "não" });
                self.set_taskbar_hidden(hide);
                if !hide {
                    use vitral_core::i18n::tr;
                    self.cmd_popup(tr("Barra do Windows à mostra").into_owned(), tr("Para esconder: Configurações › Dock › Esconder a barra do Windows.").into_owned());
                }
            }
            dock::Request::AllApps => self.toggle_launcher(crate::launcher::Mode::Apps),
            dock::Request::Google => self.sync_google(),
            dock::Request::Overview => self.toggle_overview(),
            dock::Request::ToggleAll => self.toggle_all_docks(),
            dock::Request::TurnOffHere(slot) => {
                dock::set_slot_off(&mut self.settings, slot);
                self.save_settings();
                self.sync_extra_docks();
            }
            dock::Request::TurnOff => {
                self.settings.set_bool("dock", false);
                self.save_settings();
                self.turn_off_dock();
            }
        }
    }

    // ---------- barra superior e bandeja ----------

    fn start_topbar(&mut self) {
        if self.topbar.is_some() {
            return;
        }
        let Some(g) = &self.gfx else { return };
        match TopBar::create(&g.gpu, self.hmon, &self.settings, self.opts.prints, self.hwnd) {
            Ok(mut b) => {
                b.battery = self.power;
                b.volume = self.volume.as_ref().and_then(|v| v.get());
                b.brightness = self.brightness;
                if self.net.is_none() {
                    self.net = Some(NetworkWatcher::start(self.hwnd));
                }
                if let Some(n) = &self.net {
                    b.net = n.state();
                }
                b.search_key = self.search_key;
                self.topbar = Some(b);
                self.sync_new_version();
                self.start_tray();
                if self.trash_watch.is_none() {
                    self.trash_watch = crate::shellitems::watch(self.hwnd);
                }
                if self.prod.is_none() && self.settings.get_bool("produtividade", true) {
                    let mut p = crate::prod::Prod::new(&self.settings, self.hwnd);
                    if self.opts.demo.is_none() {
                        p.tick(&mut self.settings);
                    }
                    self.prod = Some(p);
                    self.schedule_reminders();
                }
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_BAR, 2000, None);
                }
                self.update_capture();
                self.sync_regions();
                if self.island_below() > 0 {
                    self.reposition();
                }
                // A ilha fica por cima da barra.
                self.raise();
            }
            Err(e) => log::warn!("não deu para criar a barra superior: {e}"),
        }
    }

    fn stop_topbar(&mut self) {
        if let Some(mut b) = self.topbar.take() {
            log::info!("barra superior desligada");
            b.destroy();
            if self.island.below_bar {
                self.reposition();
            }
            self.tray = None;
            self.net = None;
            if let Some(id) = self.trash_watch.take() {
                unsafe {
                    let _ = windows::Win32::UI::Shell::SHChangeNotifyDeregister(id);
                }
            }
            if let Some(mut p) = self.prod.take() {
                p.save_store();
            }
            self.sync_pomodoro();
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_BAR);
                let _ = KillTimer(Some(self.hwnd), TIMER_PROD);
            }
            self.update_capture();
            self.sync_regions();
        }
    }

    /// Ícones da bandeja: recebe os avisos dos programas (repassando tudo ao Explorer).
    fn start_tray(&mut self) {
        if self.tray.is_some() || !self.settings.get_bool("barra_bandeja", true) || self.opts.demo.is_some() {
            return;
        }
        match Tray::start(self.hwnd) {
            Ok(t) => {
                // O aviso de "barra nova" faz alguns programas (Claude, ChatGPT) apagarem o ícone
                // sem mandar de novo: ele sumia até da bandeja do Windows. Onde dá para copiar os
                // ícones do Explorer (Windows 10), não avisa ninguém; no Windows 11, avisa.
                if Tray::can_import() {
                    log::info!("bandeja: recebendo os ícones dos programas (copiando os que já existem)");
                } else {
                    self.ignore_taskbar_created_until = Some(Instant::now() + Duration::from_secs(3));
                    t.broadcast(self.msg_taskbar_created);
                    log::info!("bandeja: recebendo os ícones dos programas");
                }
                self.tray = Some(t);
                // Quem não respondeu ao aviso: copia da bandeja do Explorer daqui a pouco.
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_TRAY_IMPORT, 2000, None);
                }
            }
            Err(e) => log::warn!("bandeja indisponível: {e}"),
        }
    }

    fn bar_frame(&mut self) {
        let (Some(b), Some(g)) = (&mut self.topbar, &self.gfx) else { return };
        if let Err(e) = b.frame(&g.gpu, self.capture.as_ref(), self.quality, self.tray.as_deref_mut(), self.prod.as_ref()) {
            if self.on_draw_error("barra superior", &e) {
                return;
            }
        }
        self.sync_regions();
    }

    /// Abre ou fecha a busca rápida.
    /// Registra o atalho da busca: o escolhido no menu; se outro programa já usa, o próximo livre.
    /// Registra (de novo) a tecla do microfone escolhida no menu ("Desligada" = nenhuma).
    fn register_mic_key(&mut self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(Some(self.hwnd), HK_MIC);
        }
        let want = self.settings.get("tecla_microfone").unwrap_or(MIC_KEYS[0].2).to_string();
        let Some((m, vk, name)) = MIC_KEYS.iter().find(|k| k.2 == want) else { return };
        match unsafe { RegisterHotKey(Some(self.hwnd), HK_MIC, *m | MOD_NOREPEAT, *vk) } {
            Ok(()) => log::info!("microfone: tecla {name}"),
            Err(e) => log::warn!("microfone: a tecla {name} já é de outro programa ({e})"),
        }
    }

    /// Liga/desliga o mudo do microfone e avisa na ilha.
    fn toggle_mic(&mut self) {
        match vitral_system::mic::toggle() {
            Some((muted, name)) => {
                log::info!("microfone {}: {name}", if muted { "mudo" } else { "ligado" });
                self.island.mic_muted = muted;
                self.island.show_popup(Popup::Mic { muted, name }, Instant::now());
                self.dirty = true;
                if let Some(b) = &mut self.topbar {
                    b.mic_changed(muted);
                }
            }
            None => log::warn!("microfone: nenhum microfone encontrado"),
        }
    }

    fn register_search_key(&mut self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(Some(self.hwnd), HK_SEARCH);
        }
        let want = self.settings.get("atalho_busca").unwrap_or("Alt+Espaço").to_string();
        let mut order: Vec<_> = SEARCH_KEYS.iter().filter(|(_, n)| *n == want).collect();
        order.extend(SEARCH_KEYS.iter().filter(|(_, n)| *n != want));
        let got = order.into_iter().find(|(m, _)| unsafe { RegisterHotKey(Some(self.hwnd), HK_SEARCH, *m | MOD_NOREPEAT, 0x20).is_ok() });
        self.search_key = match got {
            Some((_, name)) => {
                if *name != want {
                    log::info!("busca rápida: {want} já é de outro programa, usando {name}");
                } else {
                    log::info!("busca rápida: {name}");
                }
                name
            }
            None => {
                log::warn!("busca rápida: todos os atalhos já são de outros programas (use o botão da barra)");
                ""
            }
        };
        if let Some(b) = &mut self.topbar {
            b.search_key = self.search_key;
        }
    }

    fn toggle_launcher(&mut self, mode: crate::launcher::Mode) {
        if self.launcher_busy {
            // Chegou no meio do desenho da busca: fecha quando ele terminar.
            self.launcher_close_pending = true;
            return;
        }
        if let Some(l) = self.launcher.take() {
            crate::fadeout::push(l.win, 0.5, 0.5);
            schedule_trim();
            if let Some(d) = &mut self.search {
                d.closed();
            }
            if let Some(g) = &self.gfx {
                g.gpu.trim();
            }
            self.sync_regions();
            return;
        }
        let (Some(g), Some(d)) = (&self.gfx, &mut self.search) else { return };
        match crate::launcher::Launcher::open(&g.gpu, d, self.hwnd, self.opts.prints, mode) {
            Ok(l) => self.launcher = Some(l),
            Err(e) => log::warn!("busca rápida: não abriu ({e})"),
        }
        self.sync_regions();
    }

    fn handle_launcher(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if self.launcher_busy {
            // Mensagem que chegou enquanto a busca desenha (o Windows processa mensagens ao carregar
            // ícones). Mexer na busca agora a apagaria no meio do desenho e o Vitral cairia; perder o
            // foco só marca para fechar logo depois.
            if msg == WM_ACTIVATE && (wp.0 & 0xffff) as u32 == WA_INACTIVE {
                self.launcher_close_pending = true;
            }
            return None;
        }
        let (Some(l), Some(d)) = (&mut self.launcher, &mut self.search) else { return None };
        let (r, close, after) = l.handle(msg, wp, lp, d);
        if let crate::launcher::After::PinDock(launch) = &after {
            if let Some(dk) = &mut self.dock {
                dk.pin_launch(launch, &mut self.settings);
            }
            self.sync_dock_pins();
        }
        if let crate::launcher::After::IgnoreApp(app) = &after {
            let app = app.clone();
            self.clip_ignore(&app);
        }
        if close {
            // take() primeiro: fechar a janela manda mensagens para ela mesma, que não podem achar
            // a busca pela metade.
            if let Some(l) = self.launcher.take() {
                crate::fadeout::push(l.win, 0.5, 0.5);
            }
            schedule_trim();
            if let Some(d) = &mut self.search {
                d.closed();
            }
            if let Some(g) = &self.gfx {
                g.gpu.trim();
            }
            self.sync_regions();
            match after {
                crate::launcher::After::Paste(prev) => unsafe {
                    let _ = SetForegroundWindow(prev);
                    self.paste_to = Some((prev, 8));
                    let _ = SetTimer(Some(self.hwnd), TIMER_PASTE, 60, None);
                },
                crate::launcher::After::Command(cmd, prev) => self.run_command(cmd, prev),
                crate::launcher::After::AddApp => {
                    let files = crate::sys::choose_programs(self.hwnd);
                    if !files.is_empty() {
                        for f in &files {
                            self.add_app(f, false);
                        }
                        self.toggle_launcher(crate::launcher::Mode::Apps);
                    }
                }
                _ => {}
            }
        }
        r
    }

    // ---------- Alt+Tab ----------

    /// Mostra na ilha o nome da área de trabalho, quando ela muda.
    fn desk_popup(&mut self) {
        if let Some(text) = self.topbar.as_mut().and_then(|b| b.take_desk_change()) {
            self.island.show_popup(Popup::Agent { name: "Área de trabalho".into(), working: false, text }, Instant::now());
            self.dirty = true;
        }
    }

    /// O vigia de janelas novas só existe enquanto houver alguma regra.
    fn sync_rules_hook(&mut self) {
        let keys: Vec<String> = self.rules.list.iter().map(|r| r.key.clone()).collect();
        if let Some(b) = &mut self.topbar {
            b.rule_keys = keys;
        }
        let want = !self.rules.list.is_empty();
        unsafe {
            match (want, self.rules_hook) {
                (true, None) => {
                    let h = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_any_show), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
                    if !h.is_invalid() {
                        self.rules_hook = Some(h);
                        log::info!("regras de janela: {} ligadas", self.rules.list.len());
                    }
                }
                (false, Some(h)) => {
                    let _ = UnhookWinEvent(h);
                    self.rules_hook = None;
                    self.rule_pending.clear();
                }
                _ => {}
            }
        }
    }

    /// Alt+1 a Alt+9 (só com o dock ligado e a opção ligada). Programas que já usam essas
    /// teclas continuam com elas: o Windows recusa e o log conta quais.
    fn apply_dock_keys(&mut self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey;
        let want = self.dock.is_some() && self.settings.get_bool("dock_alt_numeros", true) && !self.safe_mode;
        for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
            d.alt_keys = want;
        }
        if want == self.dock_keys {
            return;
        }
        self.dock_keys = want;
        unsafe {
            if !want {
                for i in 0..9 {
                    let _ = UnregisterHotKey(Some(self.hwnd), HK_DOCK + i);
                }
                log::info!("dock: Alt+1 a Alt+9 desligados");
                return;
            }
            let taken: Vec<u32> = (0..9u32).filter(|i| RegisterHotKey(Some(self.hwnd), HK_DOCK + *i as i32, MOD_ALT | MOD_NOREPEAT, 0x31 + i).is_err()).map(|i| i + 1).collect();
            if taken.is_empty() {
                log::info!("dock: Alt+1 a Alt+9 abrem os apps do dock");
            } else {
                log::warn!("dock: Alt+número já usado por outro programa: {taken:?}");
            }
        }
    }

    /// Liga ou desliga o Alt+Tab do Vitral e os atalhos de organizar janelas, conforme o menu.
    fn apply_window_keys(&mut self) {
        self.apply_dock_keys();
        self.sync_google();
        let h = self.hwnd;
        for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
            d.minimize_to_icon = self.settings.get_bool("minimizar_no_dock", true);
        }
        crate::genie::set_enabled(self.settings.get_bool("efeito_genio", true) && !self.safe_mode);
        self.apply_overview_key();
        if self.settings.get_bool("alt_tab_vitral", true) {
            crate::keyhook::start(h);
        } else {
            crate::keyhook::stop();
        }
        if self.settings.get_bool("expansor_texto", false) && !self.safe_mode {
            crate::expander::start();
        } else {
            crate::expander::stop();
        }
        if self.settings.get_bool("regras_novos_arquivos", false) && !self.safe_mode {
            crate::deskgroups::start_rules(h);
        } else {
            crate::deskgroups::stop_rules();
        }
        if self.settings.get_bool("monitor_internet", false) {
            crate::netmon::start(h);
        } else {
            crate::netmon::stop();
        }
        if self.settings.get_bool("icones_clique_duplo", false) && !self.safe_mode {
            crate::deskclick::start(h);
        } else {
            crate::deskclick::stop();
        }
        let want = self.settings.get_bool("janelas_teclado", true);
        if want == self.tile_keys {
            return;
        }
        self.tile_keys = want;
        unsafe {
            if !want {
                for i in 0..crate::tiling::KEYS.len() as i32 {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(Some(h), HK_TILE + i);
                }
                for i in 0..9 {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(Some(h), HK_DESK + i);
                }
                log::info!("organizar janelas: desligado");
                return;
            }
            let mut taken = Vec::new();
            for (i, (vk, _)) in crate::tiling::KEYS.iter().enumerate() {
                if RegisterHotKey(Some(h), HK_TILE + i as i32, windows::Win32::UI::Input::KeyboardAndMouse::MOD_WIN | MOD_ALT | MOD_NOREPEAT, *vk).is_err() {
                    taken.push(*vk);
                }
            }
            for i in 0..9u32 {
                if RegisterHotKey(Some(h), HK_DESK + i as i32, windows::Win32::UI::Input::KeyboardAndMouse::MOD_WIN | MOD_ALT | MOD_NOREPEAT, 0x70 + i).is_err() {
                    taken.push(0x70 + i);
                }
            }
            if taken.is_empty() {
                log::info!("organizar janelas: Win+Alt+setas, U/I/J/K, Enter, C, O, N");
            } else {
                log::warn!("organizar janelas: teclas já usadas por outro programa: {taken:x?}");
            }
        }
    }

    fn on_switch(&mut self, cmd: usize) {
        use crate::keyhook::*;
        match cmd {
            CMD_ALT_DOWN => {
                if self.dock.as_ref().is_some_and(|d| d.alt_keys) {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_ALT_NUMBERS, 450, None);
                    }
                }
                return;
            }
            CMD_ALT_UP | CMD_ALT_OTHER => {
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), TIMER_ALT_NUMBERS);
                }
                if let Some(d) = &mut self.dock {
                    d.set_numbers(false);
                }
                return;
            }
            _ => {}
        }
        if self.switcher_busy {
            // Tecla que chegou no meio do desenho do Alt+Tab (ele processa mensagens ao pegar
            // ícones): guarda e trata logo depois, na mesma ordem.
            self.switch_queue.push(cmd);
            return;
        }
        match cmd {
            CMD_NEXT | CMD_PREV if self.switcher.is_none() => {
                // Fecha a busca, se estiver aberta: o Alt+Tab manda.
                if self.launcher.is_some() {
                    self.toggle_launcher(crate::launcher::Mode::Search);
                }
                self.switcher = crate::switcher::Switcher::new(self.hmon, self.opts.prints, cmd == CMD_PREV);
                if self.switcher.is_none() {
                    end_switching();
                }
                // Ícones só das janelas abertas agora (o resto sai da memória).
                let alive: std::collections::HashSet<isize> = crate::switcher::windows_now().iter().map(|h| h.0 as isize).collect();
                self.switch_icons.retain(|k, _| alive.contains(k));
            }
            CMD_COMMIT => {
                let h = self.switcher.as_ref().and_then(|s| s.selected());
                self.end_switch(h);
                return;
            }
            CMD_CANCEL => {
                self.end_switch(None);
                return;
            }
            CMD_CLOSE => {
                if let Some(s) = &mut self.switcher {
                    s.close_selected();
                    if s.is_empty() {
                        self.end_switch(None);
                        return;
                    }
                }
            }
            c => {
                if let Some(s) = &mut self.switcher {
                    s.step(c);
                }
            }
        }
        self.sync_regions();
    }

    fn end_switch(&mut self, to: Option<HWND>) {
        crate::keyhook::end_switching();
        let shown = self.switcher.as_ref().is_some_and(|s| s.hwnd().is_some());
        drop(self.switcher.take());
        if shown {
            if let Some(g) = &self.gfx {
                g.gpu.trim();
            }
        }
        self.sync_regions();
        if let Some(h) = to {
            switch_to(h);
        }
    }

    fn switcher_frame(&mut self) {
        let (Some(s), Some(g)) = (&mut self.switcher, &self.gfx) else { return };
        let had = s.hwnd().is_some();
        self.switcher_busy = true;
        let r = s.frame(&g.gpu, self.capture.as_ref(), self.quality, &mut self.switch_icons);
        self.switcher_busy = false;
        let shown = s.hwnd().is_some();
        if let Err(e) = r {
            log::warn!("Alt+Tab: erro ao desenhar ({e})");
            self.switch_queue.clear();
            self.end_switch(None);
            return;
        }
        if !had && shown {
            self.sync_regions();
        }
        for cmd in std::mem::take(&mut self.switch_queue) {
            self.on_switch(cmd);
        }
    }

    fn prefs_frame(&mut self) {
        if let Some(g) = &self.gfx {
            crate::preferences::frame(&g.gpu, self.capture.as_ref(), self.quality);
        }
        if !crate::preferences::is_open() {
            self.sync_regions();
        }
    }

    fn conv_frame(&mut self) {
        if let Some(g) = &self.gfx {
            crate::convwheel::frame(&g.gpu, self.capture.as_ref(), self.quality);
        }
        if !crate::convwheel::is_open() {
            self.sync_regions();
        }
    }

    /// Abre a roda de conversão com estes arquivos em volta de `at`.
    fn open_converter(&mut self, files: Vec<PathBuf>, at: POINT, shelf: bool, batch: bool) {
        let Some(g) = &self.gfx else { return };
        if let Err(e) = crate::convwheel::open(&g.gpu, self.hwnd, self.opts.prints, files, at, shelf, batch) {
            log::warn!("conversor: não deu para abrir a roda ({e})");
        }
        self.sync_regions();
    }

    /// Ctrl+Alt+C: o que estiver selecionado no Explorer ou na área de trabalho.
    /// Prévia rápida do que está selecionado no Explorer (ou na área de trabalho).
    fn quick_look(&mut self) {
        if crate::quicklook::is_open() {
            crate::quicklook::close();
            return;
        }
        match crate::selection::foreground() {
            Some(p) => {
                let Some(g) = &self.gfx else { return };
                if let Err(e) = crate::quicklook::open(&g.gpu, self.hwnd, self.opts.prints, p.files) {
                    log::warn!("prévia rápida: não deu para abrir ({e})");
                }
            }
            None => {
                let text = vitral_core::i18n::tr("Selecione um arquivo no Explorer ou na área de trabalho").into_owned();
                self.island.show_popup(Popup::Agent { name: "Prévia rápida".into(), working: false, text }, Instant::now());
                self.dirty = true;
            }
        }
    }

    /// Liga ou desliga o atalho da prévia rápida (Ctrl+Alt+P).
    fn apply_quicklook(&mut self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HK_QUICKLOOK);
            if self.settings.get_bool("previa_rapida", true) {
                if let Err(e) = RegisterHotKey(Some(self.hwnd), HK_QUICKLOOK, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'P' as u32) {
                    log::warn!("atalho Ctrl+Alt+P indisponível: {e}");
                }
            }
        }
        if !self.settings.get_bool("previa_rapida", true) {
            crate::quicklook::close();
        }
    }

    /// Abre as boas-vindas (primeiro uso, ou pelas Configurações).
    fn open_welcome(&mut self) {
        let Some(g) = &self.gfx else { return };
        let theme = self.settings.get("tema").unwrap_or("vidro_liquido").to_string();
        let mode = self.settings.get("modo").unwrap_or("escuro").to_string();
        let edge = self.settings.get("dock_borda").unwrap_or("baixo").to_string();
        if let Err(e) = crate::welcome::open(&g.gpu, self.opts.prints, &theme, &mode, &edge) {
            log::warn!("boas-vindas: não deu para abrir ({e})");
        }
        self.settings.set_bool("boas_vindas_vistas", true);
        self.save_settings();
    }

    /// Uma escolha nas boas-vindas: vale na hora.
    fn on_welcome(&mut self, o: crate::welcome::Out) {
        use crate::welcome::Out;
        match o {
            Out::Theme(k) => {
                self.settings.set("tema", k);
                crate::appearance::refresh_look(&self.settings);
                self.redraw_everything();
                crate::welcome::mark_bg_dirty();
            }
            Out::Mode(k) => {
                self.settings.set("modo", k);
                crate::appearance::refresh_look(&self.settings);
                self.redraw_everything();
                crate::welcome::mark_bg_dirty();
            }
            Out::Lang(code) => {
                self.settings.set("idioma", code);
                vitral_core::i18n::apply_setting(Some(code));
                self.redraw_everything();
                crate::preferences::relabel();
                crate::explorer::relabel();
                crate::welcome::invalidate();
            }
            Out::Edge(k) => {
                self.settings.set("dock_borda", k);
                self.settings.set("dock_estilo", "dock");
                for dock in self.dock.iter_mut().chain(&mut self.extra_docks) {
                    dock.apply_preferences(&self.settings);
                }
            }
            Out::Done => log::info!("boas-vindas: concluídas"),
        }
        self.save_settings();
        self.sync_preferences();
    }

    fn convert_selection(&mut self) {
        match crate::selection::foreground() {
            Some(p) => self.open_converter(p.files, p.at, false, false),
            None => {
                let text = vitral_core::i18n::tr("Selecione arquivos no Explorer ou na área de trabalho").into_owned();
                self.island.show_popup(Popup::Agent { name: "Conversor".into(), working: false, text }, Instant::now());
                self.dirty = true;
            }
        }
    }

    /// Põe um programa (portátil ou não) nos apps do Vitral e, se pedido, no dock. Avisa na ilha.
    fn add_app(&mut self, file: &Path, pin: bool) {
        let text = match crate::apps::add_portable(file) {
            Ok((name, target)) => {
                if let Some(d) = &mut self.search {
                    d.apps_changed();
                }
                if pin {
                    if let Some(dk) = &mut self.dock {
                        dk.pin_launch(&target, &mut self.settings);
                    }
                    self.sync_regions();
                }
                crate::text::trf(if pin { "{} está no dock e nos apps do VitralNT." } else { "{} agora está nos apps do VitralNT." }, &name)
            }
            Err(why) => vitral_core::i18n::tr(why).into_owned(),
        };
        self.island.show_popup(Popup::Agent { name: "Apps".into(), working: false, text }, Instant::now());
        self.dirty = true;
    }

    /// Liga ou desliga o item "Vitral" (pôr nos apps / no dock) do botão direito do Explorer.
    fn apply_explorer_apps(&mut self) {
        if self.settings.get_bool("menu_explorer_apps", true) {
            crate::ctxmenu::install_apps();
        } else {
            crate::ctxmenu::remove_apps();
        }
    }

    /// Liga ou desliga o atalho e o item do botão direito do Explorer.
    fn apply_converter(&mut self) {
        let on = self.settings.get_bool("conversor", true);
        unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT as ALT, MOD_CONTROL as CTRL, MOD_NOREPEAT as NOREP, RegisterHotKey as reg, UnregisterHotKey as unreg};
            // IA no texto selecionado: o atalho só copia e mostra o menu; nada roda sozinho.
            let _ = unreg(Some(self.hwnd), HK_AI);
            if self.settings.get_bool("ia_texto", true) {
                if let Err(e) = reg(Some(self.hwnd), HK_AI, CTRL | ALT | NOREP, 'A' as u32) {
                    log::warn!("atalho Ctrl+Alt+A indisponível: {e}");
                }
            }
        }
        unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
            let _ = UnregisterHotKey(Some(self.hwnd), HK_CONVERT);
            if on {
                if let Err(e) = RegisterHotKey(Some(self.hwnd), HK_CONVERT, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, 'C' as u32) {
                    log::warn!("atalho Ctrl+Alt+C indisponível: {e}");
                }
            }
        }
        if on {
            crate::ctxmenu::install();
            crate::shelf::accept_drops(self.hwnd);
        } else {
            crate::ctxmenu::remove();
            crate::convwheel::close();
        }
    }

    /// Guarda arquivos na prateleira (aparece na busca) e avisa na ilha.
    fn shelf_add(&mut self, files: Vec<PathBuf>) {
        if let Some(d) = &mut self.search {
            let n = files.len();
            d.shelf.add(files);
            let total = d.shelf.files.len();
            let text = if n == 1 { format!("1 arquivo guardado ({total} no total)") } else { format!("{n} arquivos guardados ({total} no total)") };
            self.island.show_popup(Popup::Agent { name: "Prateleira".into(), working: false, text }, Instant::now());
            self.dirty = true;
        }
    }

    fn launcher_frame(&mut self) {
        let (Some(l), Some(g), Some(d)) = (&mut self.launcher, &self.gfx, &self.search) else { return };
        self.launcher_busy = true;
        let r = l.frame(&g.gpu, self.capture.as_ref(), self.quality, d);
        self.launcher_busy = false;
        if let Err(e) = r {
            log::warn!("busca rápida: erro ao desenhar ({e})");
            drop(self.launcher.take());
            schedule_trim();
        }
        if std::mem::take(&mut self.launcher_close_pending) && self.launcher.is_some() {
            log::info!("busca: fechada depois do desenho (outra janela ficou em primeiro plano)");
            // Com a busca aberta, toggle_launcher só fecha (o modo não importa).
            self.toggle_launcher(crate::launcher::Mode::Search);
            return;
        }
        self.sync_regions();
    }

    /// Algo foi copiado: guarda no histórico; imagem depois de "recortar a tela" avisa na ilha.
    fn on_clipboard(&mut self) {
        if self.flow_fx.privacy {
            // Modo privacidade: nada vai para o histórico.
            return;
        }
        if self.clip_private.is_some_and(|t| Instant::now() < t) {
            // Modo privado temporário ("privado" na busca).
            return;
        }
        let app = cmdapp::clipboard_app();
        if !app.is_empty() && self.clip_ignored().iter().any(|x| *x == app) {
            return;
        }
        let max_age = self.settings.get("historico_apagar_horas").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 3600;
        let Some(d) = &mut self.search else { return };
        if let Some(t) = crate::launcher::read_clipboard_text(self.hwnd) {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            d.history.push_from(&t, &app, now);
            if max_age > 0 {
                d.history.prune(max_age, now);
            }
        } else if crate::launcher::clipboard_has_image() {
            let saved = self.settings.get_bool("historico_imagens", true) && d.take_image(self.hwnd);
            if d.snip_at.is_some_and(|t| t.elapsed() < Duration::from_secs(120)) {
                d.snip_at = None;
                self.island.show_popup(Popup::Agent { name: "Recorte".into(), working: false, text: "pronto: cole na IA com Ctrl+V".into() }, Instant::now());
                self.dirty = true;
            }
            if saved {
                if let Some(l) = &mut self.launcher {
                    l.rebuild_keep(d);
                    l.dirty = true;
                }
            }
        }
    }

    fn on_bar_request(&mut self, req: topbar::Request) {
        // Tarefas e lembretes podem ter mudado no painel: os widgets acompanham.
        self.sync_desktop_info();
        match req {
            topbar::Request::TurnOff => {
                self.settings.set_bool("barra_superior", false);
                self.save_settings();
                self.stop_topbar();
            }
            topbar::Request::MicMuted(muted) => {
                self.island.mic_muted = muted;
                self.dirty = true;
            }
            topbar::Request::Pomodoro => self.sync_pomodoro(),
            topbar::Request::SearchKey => {
                self.register_search_key();
                let want = self.settings.get("atalho_busca").unwrap_or("").to_string();
                if self.search_key != want {
                    let msg = windows::core::HSTRING::from(format!("O atalho {want} já é usado por outro programa.\nA busca continua em: {}", if self.search_key.is_empty() { "botão da lupa na barra" } else { self.search_key }));
                    unsafe {
                        let _ = MessageBoxW(Some(self.hwnd), &msg, w!("VitralNT"), MB_OK | MB_ICONINFORMATION);
                    }
                }
            }
            topbar::Request::WindowKeys => self.apply_window_keys(),
            topbar::Request::GameKeys => {
                self.register_mic_key();
                self.check_fullscreen();
            }
            topbar::Request::Browser => self.toggle_browser(),
            topbar::Request::Phone => self.pair_phone(),
            topbar::Request::Preferences => self.open_preferences(),
            topbar::Request::Assistant => self.toggle_assistant(),
            topbar::Request::TrayOverflow(owner, id, guid, button, point) => {
                if let Some(tray) = &self.tray
                    && let Some(index) = tray.icons.iter().position(|icon| {
                        if let Some(guid) = guid { icon.guid == Some(guid) } else { icon.owner == owner && icon.id == id }
                    }) {
                    tray.click(index, button, point);
                }
            }
            topbar::Request::RuleToggle(h) => {
                if let Some((name, on)) = self.rules.toggle(h) {
                    let text = if on { "Vai abrir sempre neste lugar".to_string() } else { "Regra apagada".to_string() };
                    self.island.show_popup(Popup::Agent { name, working: false, text }, Instant::now());
                    self.dirty = true;
                }
                self.sync_rules_hook();
            }
            topbar::Request::ClearRules => {
                self.rules.clear();
                self.sync_rules_hook();
            }
            topbar::Request::ClearShelf => {
                if let Some(d) = &mut self.search {
                    d.shelf.clear();
                }
            }
            topbar::Request::Start => {
                // O menu Iniciar do Vitral é a busca com os apps mais usados e os botões de energia.
                if self.search.is_some() && self.settings.get_bool("iniciar_do_vitral", true) {
                    self.toggle_launcher(crate::launcher::Mode::Start);
                } else {
                    vitral_shell::vdesk::open_start();
                }
            }
            topbar::Request::Reminders => {
                if let Some(p) = &mut self.prod {
                    p.save_store();
                }
                self.schedule_reminders();
            }
            topbar::Request::None => {}
        }
    }

    /// O temporizador da ilha acompanha o Pomodoro (correndo); pausado ou parado, some.
    fn sync_pomodoro(&mut self) {
        use vitral_productivity::pomodoro::Phase;
        let t = self.prod.as_ref().and_then(|p| match p.pomo.state {
            vitral_productivity::pomodoro::State::Running { end } => Some((end, p.pomo.total(), p.pomo.phase)),
            _ => None,
        });
        if let Some((end, total, phase)) = t {
            if self.island.timer.is_none_or(|(e, _)| e != end) {
                self.island.timer = Some((end, total));
                self.sync_desktop_info();
            }
            self.island.timer_label = match phase {
                Phase::Focus => "Foco restante",
                Phase::Short => "Pausa curta",
                Phase::Long => "Pausa longa",
            };
            self.pomo_timer = true;
        } else if self.pomo_timer {
            self.island.timer = None;
            self.sync_desktop_info();
            self.island.timer_label = "Temporizador";
            self.pomo_timer = false;
        }
        self.dirty = true;
        if let Some(b) = &mut self.topbar {
            b.dirty = true;
        }
    }

    /// Liga ou desliga o vigia de cópias, instaladores, downloads e bateria dos periféricos.
    fn apply_island_activities(&mut self) {
        let on = self.settings.get_bool("ilha_atividades", true);
        if on == self.island_activities {
            return;
        }
        self.island_activities = on;
        crate::activity::configure(self.hwnd, on, self.flow_wants_images());
        if !on {
            self.island.tasks.clear();
            self.dirty = true;
        }
    }

    /// Lista nova de cópias, instalações e downloads.
    fn on_tasks(&mut self, tasks: Vec<crate::activity::Task>) {
        let was_empty = self.island.tasks.is_empty();
        if was_empty && !tasks.is_empty() {
            log::info!("ilha: {} atividade(s) em andamento", tasks.len());
        }
        self.scan_tasks = tasks;
        self.island.tasks = self.scan_tasks.iter().chain(self.phone_tasks.iter()).cloned().collect();
        if was_empty && !self.island.tasks.is_empty() {
            self.raise();
        }
        self.dirty = true;
    }

    /// Bateria dos periféricos: avisa uma vez quando um fica com 15% ou menos.
    fn on_batteries(&mut self, list: Vec<(String, u8)>) {
        if self.peripheral_batteries != list {
            self.peripheral_batteries = list.clone();
            self.sync_desktop_info();
        }
        self.battery_warned.retain(|n| list.iter().any(|(x, b)| x == n && *b <= 20));
        let low = list.into_iter().find(|(n, b)| *b <= 15 && !self.battery_warned.contains(n));
        if let Some((name, percent)) = low {
            log::info!("bateria fraca em periférico: {percent}%");
            self.battery_warned.push(name.clone());
            self.island.show_popup(Popup::LowBattery { name, percent }, Instant::now());
            self.raise();
            self.dirty = true;
        }
    }

    /// Caps Lock / Num Lock: indicador na pílula e aviso rápido quando muda.
    fn check_locks(&mut self, from_key: bool) {
        let (caps, num) = unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_NUMLOCK};
            ((GetKeyState(VK_CAPITAL.0 as i32) & 1) != 0, (GetKeyState(VK_NUMLOCK.0 as i32) & 1) != 0)
        };
        let old = self.locks.replace((caps, num));
        self.island.caps = caps;
        let Some((old_caps, old_num)) = old else { return };
        let popup = if caps != old_caps {
            Some(Popup::Lock { caps: true, on: caps })
        } else if num != old_num && from_key {
            Some(Popup::Lock { caps: false, on: num })
        } else {
            None
        };
        let changed = caps != old_caps || popup.is_some();
        if let Some(p) = popup {
            self.island.show_popup(p, Instant::now());
            self.raise();
        }
        if changed {
            self.dirty = true;
        }
    }

    /// Próximo compromisso: aparece na ilha 15 min antes e some 5 min depois de começar.
    fn check_event(&mut self) {
        let now = Instant::now();
        if self.event_checked.is_some_and(|t| now.duration_since(t) < Duration::from_secs(20)) {
            return;
        }
        self.event_checked = Some(now);
        let ev = self.prod.as_ref().and_then(|p| {
            let m = crate::prod::now_min();
            let mut list = p.events(m - 5, m + 15);
            list.retain(|o| !o.all_day && o.start >= m - 5 && o.start <= m + 15);
            list.sort_by_key(|o| o.start);
            list.into_iter().next().map(|o| {
                let left = o.start - m;
                let when = if left <= 0 { "Agora".to_string() } else { format!("Em {left} min") };
                let title = if o.title.trim().is_empty() { "Compromisso".to_string() } else { o.title };
                (title, vitral_core::i18n::tr(&when).into_owned())
            })
        });
        if ev != self.island.event {
            self.island.event = ev;
            self.dirty = true;
        }
    }

    /// Pendrive ou disco externo entrou ou saiu.
    fn on_device_change(&mut self, event: u32, lp: LPARAM) {
        const DBT_DEVICEARRIVAL: u32 = 0x8000;
        const DBT_DEVICEREMOVECOMPLETE: u32 = 0x8004;
        const DBT_DEVTYP_VOLUME: u32 = 2;
        if !(event == DBT_DEVICEARRIVAL || event == DBT_DEVICEREMOVECOMPLETE) || lp.0 == 0 {
            return;
        }
        #[repr(C)]
        struct Volume {
            size: u32,
            kind: u32,
            reserved: u32,
            mask: u32,
            flags: u16,
        }
        let v = unsafe { &*(lp.0 as *const Volume) };
        if v.kind != DBT_DEVTYP_VOLUME || v.flags & 0x0002 != 0 {
            // Rede mapeada (DBTF_NET) não conta.
            return;
        }
        let Some(i) = (0..26).find(|i| v.mask & (1 << i) != 0) else { return };
        let letter = (b'A' + i as u8) as char;
        let connected = event == DBT_DEVICEARRIVAL;
        let label = if connected { drive_label(letter) } else { String::new() };
        if connected && !drive_is_external(letter) {
            return;
        }
        log::info!("unidade {letter}: {}", if connected { "conectada" } else { "removida" });
        self.island.show_popup(Popup::Drive { letter, label, connected }, Instant::now());
        self.raise();
        self.dirty = true;
    }

    /// Programa o relógio para o próximo lembrete (no máximo 1 min de espera por vez).
    fn schedule_reminders(&mut self) {
        self.sync_desktop_info();
        let next = self.prod.as_ref().and_then(|p| p.next_reminder_in());
        unsafe {
            match next {
                Some(d) => {
                    let _ = SetTimer(Some(self.hwnd), TIMER_PROD, d.as_millis().clamp(300, 60_000) as u32, None);
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), TIMER_PROD);
                }
            }
        }
    }

    fn check_reminders(&mut self) {
        let due = self.prod.as_mut().map(|p| p.due_reminders()).unwrap_or_default();
        if !due.is_empty() {
            let text = due.iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join(" · ");
            log::info!("lembrete: {} aviso(s)", due.len());
            let items = due.iter().map(|r| r.text.clone()).collect();
            self.island.show_popup(Popup::Reminder { text, items }, Instant::now());
            unsafe {
                let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONASTERISK);
            }
            self.raise();
            self.dirty = true;
            if let Some(b) = &mut self.topbar {
                b.on_panel_data();
            }
        }
        self.schedule_reminders();
    }

    /// Botões do aviso de lembrete: "Adiar 10 min" avisa de novo; "Feito" só fecha.
    fn click_reminder_popup(&mut self, x: f32, y: f32) -> bool {
        let Some((Popup::Reminder { items, .. }, _)) = self.island.popup.clone() else { return false };
        let (w, _) = self.win_size();
        let shape = self.island.visible(w, self.scale);
        let [snooze, done] = crate::draw::reminder_buttons(shape, self.scale);
        if crate::draw::hit(&snooze, x, y) {
            if let Some(p) = &mut self.prod {
                let now = crate::prod::now_min();
                for t in &items {
                    p.store.snooze(t, now, 10);
                }
                p.store.save();
            }
            log::info!("lembrete: adiado 10 min");
            self.schedule_reminders();
            if let Some(b) = &mut self.topbar {
                b.on_panel_data();
            }
        } else if !crate::draw::hit(&done, x, y) {
            return false;
        }
        self.island.popup = None;
        self.dirty = true;
        true
    }

    /// O Explorer reiniciou: a barra voltou e o dock precisa se reposicionar.
    fn on_taskbar_created(&mut self) {
        if self.ignore_taskbar_created_until.is_some_and(|t| Instant::now() < t) {
            return;
        }
        log::info!("o Explorer reiniciou");
        if self.toasts.take().is_some() {
            self.sync_toasts();
        }
        if let Some(d) = &self.desktop {
            d.rebuild();
        }
        if let Some(t) = &self.tray {
            t.reassert();
        }
        if let Some(b) = &mut self.topbar {
            b.place_appbar_again();
        }
        if self.taskbar_hidden {
            self.hook_tray();
            std::thread::spawn(vitral_shell::taskbar::hide);
        }
        for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
            unsafe {
                let _ = DeregisterShellHookWindow(d.hwnd);
                let _ = RegisterShellHookWindow(d.hwnd);
            }
            d.place();
            d.refresh_windows();
        }
    }

    fn set_island_pos(&mut self, pos: island::Pos) {
        log::info!("ilha: posição {}", pos.key());
        self.island.pos = pos;
        self.settings.set("ilha_posicao", pos.key());
        self.save_settings();
        self.region = None;
        self.reposition();
        self.bg_dirty = true;
        self.dirty = true;
    }

    /// Nos cantos de cima, a ilha fica logo abaixo da barra superior (para não cobrir os ícones dela).
    fn island_below(&self) -> i32 {
        let corner = matches!(self.island.pos, island::Pos::TopLeft | island::Pos::TopRight);
        if corner && self.topbar.is_some() { (crate::topbar::BAR_H * self.scale).round() as i32 } else { 0 }
    }

    /// Os monitores mudaram e já sossegaram: põe tudo no lugar, uma vez.
    fn display_settled(&mut self) {
        watchdog::busy(watchdog::Ui::Display);
        let t0 = Instant::now();
        if let Some(d) = &self.desktop {
            d.rebuild();
        }
        if !sys::monitors().contains(&self.hmon) {
            self.hmon = sys::primary_monitor();
        }
        self.reposition();
        crate::overview::close();
        crate::dockweather::close();
        for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
            d.apply_display();
        }
        self.sync_extra_docks();
        self.capture = None;
        self.capture_tries = 0;
        self.update_capture();
        if let (Some(b), Some(g)) = (&mut self.topbar, &self.gfx) {
            b.place(&g.gpu);
        }
        self.flow_display_changed();
        self.night.reapply(&self.settings);
        log::info!("monitores: tudo no lugar em {} ms", t0.elapsed().as_millis());
    }

    fn reposition(&mut self) {
        self.island.below_bar = self.island_below() > 0;
        let r = place_on(self.hmon, self.scale, self.island.pos, self.island_below());
        self.move_window(r);
    }

    /// Leva a ilha para outro monitor (a parte gráfica é refeita lá).
    /// Ilha no monitor onde o mouse está (verificado a cada 2 s, sem gancho de mouse).
    fn follow_mouse(&mut self) {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let h = unsafe { windows::Win32::Graphics::Gdi::MonitorFromPoint(pt, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST) };
        if h != self.hmon && !h.is_invalid() {
            self.move_to_monitor(h);
        }
    }

    /// Depois de um monitor sair ou voltar: põe a ilha e o dock onde estavam nesta combinação de telas.
    fn apply_screen_profile(&mut self) {
        let key = crate::deskicons::monitors_key();
        let all = sys::monitors();
        let pick = |v: Option<&str>| v.and_then(|v| v.parse::<usize>().ok()).and_then(|i| all.get(i.wrapping_sub(1)).copied());
        if self.settings.get("monitor") != Some("mouse") {
            match self.settings.get(&format!("monitor@{key}")) {
                Some("principal") => self.move_to_monitor(sys::primary_monitor()),
                v => {
                    if let Some(h) = pick(v) {
                        self.move_to_monitor(h);
                    }
                }
            }
        }
        if let Some(h) = pick(self.settings.get(&format!("dock_monitor@{key}"))) {
            if let Some(d) = &mut self.dock {
                d.set_home(h);
            }
            self.sync_extra_docks();
        }
    }

    fn move_to_monitor(&mut self, hmon: HMONITOR) {
        if hmon == self.hmon {
            return;
        }
        log::info!("ilha indo para o monitor {:?}", sys::monitor_info(hmon).rcMonitor);
        let r = place_on(hmon, self.scale, self.island.pos, self.island_below());
        self.move_window(r);
    }

    fn move_window(&mut self, r: RECT) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
        }
    }

    fn on_window_moved(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rc);
        }
        let resized = (rc.right - rc.left) != (self.win_rect.right - self.win_rect.left)
            || (rc.bottom - rc.top) != (self.win_rect.bottom - self.win_rect.top);
        self.win_rect = rc;
        let hmon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        if hmon != self.hmon && self.gfx.is_some() {
            self.rebuild_graphics();
            return;
        }
        if resized {
            if let Some(g) = &mut self.gfx {
                let _ = g.surface.resize(&g.gpu, (rc.right - rc.left) as u32, (rc.bottom - rc.top) as u32);
            }
            self.region = None;
        }
        if let Some(c) = &self.capture {
            c.set_regions(&[rc]);
        }
        self.bg_dirty = true;
        self.dirty = true;
    }

    /// Cores da música no dock e na Central de controle: a cor da capa enquanto toca.
    fn update_music_tint(&mut self) {
        let on = self.settings.get_bool("cores_musica", true);
        let color = self
            .media_info
            .as_ref()
            .filter(|i| on && i.playing)
            .and(self.media_art.as_ref())
            .map(|a| a.accent);
        if crate::musictint::set(color) {
            for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
                d.music_tint_changed();
            }
            if let Some(b) = &mut self.topbar {
                b.music_tint_changed();
            }
        }
    }

    /// Liga ou desliga o pulso do player no dock (só com a opção ligada e a música tocando).
    fn music_pulse_tick(&mut self) {
        let playing = self.media_info.as_ref().filter(|i| i.playing && !i.app_id.is_empty()).map(|i| i.app_id.clone());
        let on = self.settings.get_bool("dock_pulso_musica", false) && !crate::appearance::reduced_motion() && self.dock.is_some();
        let level = match (on, &playing, &self.volume) {
            (true, Some(_), Some(v)) => {
                let vol = v.get().map(|(l, m)| if m { 0.0 } else { l }).unwrap_or(1.0).max(0.05);
                Some((v.peak() / vol).clamp(0.0, 1.0).sqrt())
            }
            _ => None,
        };
        for d in self.dock.iter_mut().chain(&mut self.extra_docks) {
            d.set_pulse(level.zip(playing.as_deref()).map(|(l, id)| (id, l)));
        }
        unsafe {
            if level.is_some() {
                let _ = SetTimer(Some(self.hwnd), TIMER_MUSIC_PULSE, 33, None);
            } else {
                let _ = KillTimer(Some(self.hwnd), TIMER_MUSIC_PULSE);
            }
        }
    }

    fn on_media(&mut self) {
        self.music_pulse_tick();
        watchdog::busy(watchdog::Ui::Music);
        let Some(m) = &self.media else { return };
        let (info, art, _) = m.snapshot();
        let has = info.as_ref().is_some_and(|i| !(i.title.is_empty() && i.artist.is_empty()));
        let playing = info.as_ref().is_some_and(|i| i.playing);
        self.island.set_media(has, playing, Instant::now());
        self.media_info = if has { info } else { None };
        self.media_art = if has { art } else { None };
        self.players = m.players();
        self.update_music_tint();
        self.refresh_player_vol(false);
        crate::miniplayer::invalidate();
        self.request_lyrics();
        self.sync_desktop_info();
        self.dirty = true;
    }

    /// Pede a letra quando a música muda (se as letras estiverem ligadas).
    fn request_lyrics(&mut self) {
        let key = self.media_info.as_ref().map(|i| (i.title.clone(), i.artist.clone()));
        if key == self.lyrics_for {
            return;
        }
        self.lyrics_for = key;
        self.lyrics = None;
        self.lyrics_req = None;
        self.island.has_lyrics = false;
        if !self.lyrics_on {
            return;
        }
        if let Some(i) = &self.media_info {
            self.lyrics_seq += 1;
            let track = Track { title: i.title.clone(), artist: i.artist.clone(), album: i.album.clone(), duration: i.duration };
            self.lyrics_req = Some(vitral_lyrics::fetch(track, self.lyrics_seq, self.hwnd));
        }
    }

    fn on_lyrics(&mut self, id: usize) {
        watchdog::busy(watchdog::Ui::Lyrics);
        let Some(req) = &self.lyrics_req else { return };
        if req.id != id {
            return;
        }
        match req.take() {
            Some(vitral_lyrics::Outcome::Found(l)) => {
                self.lyrics = Some(l);
                self.island.has_lyrics = true;
            }
            Some(vitral_lyrics::Outcome::Failed) => {
                // Sem internet: tenta de novo quando a música mudar.
                self.lyrics_for = None;
            }
            _ => {}
        }
        self.lyrics_req = None;
        self.dirty = true;
    }

    /// Linha atual da letra e quanto falta para a próxima.
    fn lyric_now(&self) -> Option<(&str, Option<Duration>)> {
        let (l, info) = (self.lyrics.as_ref()?, self.media_info.as_ref()?);
        let pos = info.position_now();
        let line = l.index_at(pos).map(|i| l.lines[i].text.as_str()).unwrap_or("");
        Some((line, if info.playing { l.next_change(pos) } else { None }))
    }

    /// Próxima linha da letra (para mostrar apagada embaixo da atual).
    fn lyric_next(&self) -> Option<String> {
        let (l, info) = (self.lyrics.as_ref()?, self.media_info.as_ref()?);
        let pos = info.position_now();
        let next = l.index_at(pos).map(|i| i + 1).unwrap_or(0);
        l.lines.get(next).map(|n| n.text.clone())
    }

    /// Clique na ilha aberta sem música: temporizador.
    /// Parte da ilha aberta abaixo das abas (ou a ilha toda no painel de agentes e fechada).
    fn body_shape(&self) -> vitral_glass::ShapeRect {
        let shape = self.island.visible(self.win_size().0, self.scale);
        if self.island.kind == Kind::Expanded && !self.island.agents_panel { draw::body(shape, self.scale) } else { shape }
    }

    /// Link (http/https) que está na área de transferência agora, se houver.
    fn copied_link(&self) -> Option<String> {
        if let Some((at, v)) = &*self.copied_cache.borrow() {
            if at.elapsed() < Duration::from_millis(1500) {
                return v.clone();
            }
        }
        let v = self.read_copied_link();
        *self.copied_cache.borrow_mut() = Some((Instant::now(), v.clone()));
        v
    }

    fn read_copied_link(&self) -> Option<String> {
        let t = crate::launcher::read_clipboard_text(self.hwnd)?;
        let t = t.trim();
        let ok = (t.starts_with("https://") || t.starts_with("http://")) && t.len() < 2048 && !t.contains(char::is_whitespace);
        ok.then(|| t.to_string())
    }

    /// Linhas da aba de lista aberta.
    fn tab_list(&self) -> Vec<draw::ListItem> {
        use crate::island::{LIST_MAX, Tab};
        use crate::text::glyph;
        let flash = self.list_flash.filter(|(_, t)| t.elapsed() < Duration::from_millis(1400)).map(|(i, _)| i);
        let item = |i: usize, g: &'static str, title: String, sub: String, on: bool| draw::ListItem { glyph: g, title, sub, on: on || flash == Some(i), close: false };
        let one_line = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect::<String>();
        match self.island.view() {
            Tab::Notes => {
                let Some(p) = &self.prod else { return Vec::new() };
                let ids = self.note_matches();
                let others = ids.len();
                let head = match &self.note_query {
                    // Buscando: a primeira linha conta o que achou e volta para a nota.
                    Some(q) => draw::ListItem {
                        glyph: "\u{E721}",
                        title: if q.text.trim().is_empty() {
                            vitral_core::i18n::tr("Digite para buscar nas notas").into_owned()
                        } else if others == 0 {
                            vitral_core::i18n::tr("Nenhuma nota com esse texto").into_owned()
                        } else {
                            crate::text::trf("{} notas encontradas", &others.to_string())
                        },
                        sub: vitral_core::i18n::tr("Enter abre a primeira · Esc volta para a nota").into_owned(),
                        on: false,
                        close: false,
                    },
                    None => draw::ListItem {
                        glyph: glyph::ADD,
                        title: vitral_core::i18n::tr("Nova nota").into_owned(),
                        // Com mais notas do que cabem: quantas existem, a rodinha e a busca.
                        sub: if others > crate::island::NOTE_ROWS { crate::text::trf("{} notas · role ou Ctrl+F para buscar", &(others + 1).to_string()) } else { String::new() },
                        on: false,
                        close: false,
                    },
                };
                let mut v = vec![head];
                for n in ids.iter().skip(self.note_scroll).take(crate::island::NOTE_ROWS).filter_map(|id| p.store.notes.iter().find(|n| n.id == *id)) {
                    let first = n.text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
                    let rest: String = n.text.lines().skip_while(|l| l.trim() != first).skip(1).collect::<Vec<_>>().join(" ");
                    v.push(draw::ListItem { glyph: "\u{E70B}", title: one_line(first), sub: one_line(&rest), on: false, close: true });
                }
                v
            }
            Tab::Links => {
                let copied = self.copied_link();
                let mut v = vec![draw::ListItem {
                    glyph: glyph::ADD,
                    title: vitral_core::i18n::tr("Adicionar o link copiado").into_owned(),
                    sub: match &copied {
                        Some(u) => link_label(u).0,
                        None => vitral_core::i18n::tr("Copie um link (texto, playlist, vídeo, site) e clique aqui").into_owned(),
                    },
                    on: flash == Some(0),
                    close: false,
                }];
                for (i, u) in self.links.iter().flatten().take(LIST_MAX - 1).enumerate() {
                    let (title, sub, g) = link_label(u);
                    v.push(draw::ListItem { glyph: g, title, sub, on: false, close: true });
                    let _ = i;
                }
                v
            }
            Tab::Clips => self
                .search
                .as_ref()
                .map(|d| d.history.items.iter().take(LIST_MAX).enumerate().map(|(i, c)| item(i, "\u{E77F}", one_line(&c.text), c.app.trim_end_matches(".exe").to_string(), false)).collect())
                .unwrap_or_default(),
            Tab::Shelf => self
                .search
                .as_ref()
                .map(|d| {
                    d.shelf.files.iter().rev().take(LIST_MAX).enumerate().map(|(i, p)| {
                        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let dir = p.parent().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        item(i, "\u{E8A5}", name, dir, false)
                    }).collect()
                })
                .unwrap_or_default(),
            Tab::Audio => self.audio_outs.iter().take(LIST_MAX).enumerate().map(|(i, o)| item(i, glyph::HEADPHONE, o.name.clone(), o.full.clone(), o.default)).collect(),
            _ => Vec::new(),
        }
    }

    /// Clique na fileira de abas ou nas abas novas (listas e controles).
    fn click_tabs(&mut self, x: f32, y: f32) -> bool {
        use crate::island::Tab;
        if self.island.kind != Kind::Expanded || self.island.agents_panel {
            return false;
        }
        let shape = self.island.visible(self.win_size().0, self.scale);
        for (b, r) in draw::tab_bar(&self.island, shape, self.scale) {
            if draw::hit(&r, x, y) {
                match b {
                    draw::TabBtn::Settings => self.open_preferences(),
                    draw::TabBtn::Tab(t) => {
                        log::info!("ilha: aba {}", draw::tab_name(b));
                        if self.island.view() == Tab::Notes && t != Tab::Notes {
                            self.finish_note();
                        }
                        self.island.set_tab(t);
                        self.list_flash = None;
                        if t == Tab::Notes {
                            self.open_notes();
                        }
                        if t == Tab::Links && self.links.is_none() {
                            self.links = Some(load_links());
                        }
                        if t == Tab::Audio {
                            self.audio_outs = vitral_system::audio::outputs();
                        }
                        self.island.tab_rows = self.tab_list().len();
                    }
                }
                self.dirty = true;
                return true;
            }
        }
        let body = draw::body(shape, self.scale);
        let view = self.island.view();
        match view {
            Tab::Controls => self.drag_controls(x, y, true),
            Tab::Notes => self.click_notes(x, y, body),
            Tab::Links | Tab::Clips | Tab::Shelf | Tab::Audio => {
                let n = self.tab_list().len();
                let rows = draw::list_rows(body, self.scale, n);
                let Some(i) = rows.iter().position(|r| draw::hit(r, x, y)) else { return false };
                match view {
                    Tab::Links => {
                        if i == 0 {
                            *self.copied_cache.borrow_mut() = None;
                            match self.copied_link() {
                                Some(u) => {
                                    let links = self.links.get_or_insert_with(load_links);
                                    links.retain(|l| *l != u);
                                    links.insert(0, u.clone());
                                    links.truncate(30);
                                    save_links(links);
                                    log::info!("ilha: link guardado ({})", link_label(&u).0);
                                    self.list_flash = Some((0, Instant::now()));
                                }
                                None => log::info!("ilha: nada de link copiado para guardar"),
                            }
                        } else if let Some(u) = self.links.as_ref().and_then(|l| l.get(i - 1)).cloned() {
                            if draw::hit(&draw::list_close(&rows[i], self.scale), x, y) {
                                if let Some(l) = &mut self.links {
                                    l.remove(i - 1);
                                    save_links(l);
                                }
                            } else {
                                log::info!("ilha: abrindo link {}", link_label(&u).0);
                                crate::apps::launch(&u);
                            }
                        }
                    }
                    Tab::Clips => {
                        if let Some(c) = self.search.as_ref().and_then(|d| d.history.items.get(i)) {
                            if crate::assistant::copy_text(&c.text) {
                                self.list_flash = Some((i, Instant::now()));
                            }
                        }
                    }
                    Tab::Shelf => {
                        if let Some(p) = self.search.as_ref().and_then(|d| d.shelf.files.iter().rev().nth(i)) {
                            crate::apps::launch(&p.to_string_lossy());
                        }
                    }
                    _ => {
                        if let Some(o) = self.audio_outs.get(i) {
                            log::info!("ilha: saída de som {}", o.name);
                            vitral_system::audio::set_default(&o.id);
                            self.audio_outs = vitral_system::audio::outputs();
                        }
                    }
                }
                self.dirty = true;
                true
            }
            _ => false,
        }
    }

    /// Rola a lista de notas uma linha (só com o mouse sobre ela). Devolve se tratou a rodinha.
    fn scroll_notes(&mut self, down: bool) -> bool {
        if self.island.kind != Kind::Expanded || self.island.agents_panel || self.island.view() != crate::island::Tab::Notes {
            return false;
        }
        let Some(p) = &self.prod else { return false };
        let (w, _) = self.win_size();
        let visible = self.island.visible(w, self.scale);
        let (bx, below) = draw::notes_layout(draw::body(visible, self.scale), self.scale);
        let Some((x, y)) = self.cursor else { return false };
        if y < bx.bottom || y > below.y + below.h || x < below.x || x > below.x + below.w {
            return false;
        }
        let _ = p;
        let others = self.note_matches().len();
        let max = others.saturating_sub(crate::island::NOTE_ROWS);
        let next = if down { (self.note_scroll + 1).min(max) } else { self.note_scroll.saturating_sub(1) };
        if next != self.note_scroll {
            self.note_scroll = next;
            self.dirty = true;
        }
        true
    }

    /// Notas da lista embaixo da caixa: todas menos a aberta; buscando, as que têm todas as
    /// palavras (sem diferença de acentos), em qualquer nota.
    fn note_matches(&self) -> Vec<u64> {
        let Some(p) = &self.prod else { return Vec::new() };
        match &self.note_query {
            Some(q) => {
                let words: Vec<String> = crate::command::plain(q.text.trim()).split_whitespace().map(str::to_string).collect();
                p.store
                    .notes
                    .iter()
                    .filter(|n| {
                        let t = crate::command::plain(&n.text);
                        words.iter().all(|w| t.contains(w.as_str()))
                    })
                    .map(|n| n.id)
                    .collect()
            }
            None => p.store.notes.iter().filter(|n| Some(n.id) != self.note_id).map(|n| n.id).collect(),
        }
    }

    /// Ctrl+F: entra ou sai da busca nas notas.
    fn toggle_note_search(&mut self) {
        if self.note_query.is_some() {
            self.note_query = None;
        } else {
            self.commit_note();
            self.note_query = Some(crate::textedit::TextEdit::new("Buscar nas notas…", false));
        }
        self.note_scroll = 0;
        self.dirty = true;
    }

    /// Abre uma nota na caixa (salvando a de antes e saindo da busca).
    fn open_note(&mut self, id: u64) {
        self.note_query = None;
        self.note_scroll = 0;
        self.commit_note();
        if let (Some(cur), Some(p)) = (self.note_id, &mut self.prod) {
            if p.store.notes.iter().any(|n| n.id == cur && n.text.trim().is_empty()) {
                p.store.notes.retain(|n| n.id != cur);
                p.dirty_store = true;
            }
        }
        let text = self.prod.as_ref().and_then(|p| p.store.notes.iter().find(|n| n.id == id)).map(|n| n.text.clone()).unwrap_or_default();
        if let Some(ed) = &mut self.note_edit {
            ed.set(&text);
        }
        self.note_id = Some(id);
        self.dirty = true;
    }

    /// Abre a aba de notas com a nota mais recente na caixa.
    fn open_notes(&mut self) {
        self.note_scroll = 0;
        self.note_query = None;
        let ed = self.note_edit.get_or_insert_with(|| crate::textedit::TextEdit::new("Escreva uma nota…", true));
        match self.prod.as_ref().and_then(|p| p.store.notes.first()) {
            Some(n) if self.note_id.is_none() || self.note_id == Some(n.id) => {
                ed.set(&n.text);
                self.note_id = Some(n.id);
            }
            Some(_) => {}
            None => {
                ed.set("");
                self.note_id = None;
            }
        }
    }

    /// Guarda o que está na caixa na nota atual (cria a nota no primeiro caractere).
    fn commit_note(&mut self) {
        let (Some(ed), Some(p)) = (&self.note_edit, &mut self.prod) else { return };
        let text = ed.text.clone();
        match self.note_id {
            Some(id) => {
                if let Some(n) = p.store.notes.iter_mut().find(|n| n.id == id) {
                    if n.text != text {
                        n.text = text;
                        p.dirty_store = true;
                    }
                } else if !text.trim().is_empty() {
                    self.note_id = Some(p.store.add_note(&text));
                    p.dirty_store = true;
                }
            }
            None if !text.trim().is_empty() => {
                self.note_id = Some(p.store.add_note(&text));
                p.dirty_store = true;
            }
            None => {}
        }
    }

    /// Para de digitar: salva, apaga nota que ficou vazia e solta a ilha.
    fn finish_note(&mut self) {
        if self.note_edit.is_none() {
            return;
        }
        self.commit_note();
        if let (Some(id), Some(p)) = (self.note_id, &mut self.prod) {
            if p.store.notes.iter().any(|n| n.id == id && n.text.trim().is_empty()) {
                p.store.notes.retain(|n| n.id != id);
                p.dirty_store = true;
                self.note_id = None;
            }
        }
        if let Some(p) = &mut self.prod {
            p.save_store();
        }
        self.note_focus = false;
        self.note_query = None;
        self.island.hold = false;
        self.dirty = true;
    }

    /// Clique na aba de notas: caixa (começa a digitar), "Nova nota", outra nota ou o "x".
    fn click_notes(&mut self, x: f32, y: f32, body: vitral_glass::ShapeRect) -> bool {
        if self.prod.is_none() {
            return false;
        }
        let (bx, below) = draw::notes_layout(body, self.scale);
        if draw::hit(&bx, x, y) {
            let editing = match (&mut self.note_query, &mut self.note_edit) {
                (Some(q), _) => Some(q),
                (None, e) => e.as_mut(),
            };
            if let (Some(ed), Some(g)) = (editing, &self.gfx) {
                let shift = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10) } < 0;
                ed.click(x, y, shift, &g.gpu.dwrite, &g.fonts.body, self.scale);
            }
            if !self.note_focus {
                self.note_focus = true;
                self.island.hold = true;
                unsafe {
                    let _ = SetForegroundWindow(self.hwnd);
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.hwnd));
                }
            }
            self.dirty = true;
            return true;
        }
        let n = self.tab_list().len();
        let rows = draw::list_rows(below, self.scale, n);
        let Some(i) = rows.iter().position(|r| draw::hit(r, x, y)) else { return false };
        self.commit_note();
        let others: Vec<u64> = self.note_matches().into_iter().skip(self.note_scroll).take(crate::island::NOTE_ROWS).collect();
        if i == 0 && self.note_query.is_some() {
            // Buscando: a primeira linha volta para a nota.
            self.note_query = None;
            self.note_scroll = 0;
        } else if i > 0 && self.note_query.is_some() && !others.get(i - 1).is_some_and(|_| draw::hit(&draw::list_close(&rows[i], self.scale), x, y)) {
            if let Some(&id) = others.get(i - 1) {
                self.open_note(id);
            }
        } else if i == 0 {
            // Nova nota: caixa vazia, já pronta para digitar.
            self.finish_note();
            self.note_id = None;
            if let Some(ed) = &mut self.note_edit {
                ed.set("");
            }
            self.note_focus = true;
            self.island.hold = true;
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.hwnd));
            }
        } else if let Some(&id) = others.get(i - 1) {
            if draw::hit(&draw::list_close(&rows[i], self.scale), x, y) {
                if let Some(p) = &mut self.prod {
                    p.store.notes.retain(|n| n.id != id);
                    p.dirty_store = true;
                    p.save_store();
                }
                log::info!("ilha: nota apagada");
            } else {
                self.finish_note();
                let text = self.prod.as_ref().and_then(|p| p.store.notes.iter().find(|n| n.id == id)).map(|n| n.text.clone()).unwrap_or_default();
                if let Some(ed) = &mut self.note_edit {
                    ed.set(&text);
                }
                self.note_id = Some(id);
            }
        }
        self.dirty = true;
        true
    }

    /// Volume e brilho na aba de controles (clique ou arrastar).
    fn drag_controls(&mut self, x: f32, y: f32, click: bool) -> bool {
        let body = self.body_shape();
        let [(vi, vb, vh), (_, bb, bh)] = draw::controls_layout(body, self.scale);
        let frac = |b: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F| ((x - b.left) / (b.right - b.left)).clamp(0.0, 1.0);
        if let Some(v) = &self.volume {
            if click && draw::hit(&vi, x, y) {
                if let Some((_, mute)) = v.get() {
                    v.set_mute(!mute);
                }
                self.dirty = true;
                return true;
            }
            if draw::hit(&vh, x, y) {
                v.set(frac(vb));
                if v.get().is_some_and(|(_, m)| m) {
                    v.set_mute(false);
                }
                self.dirty = true;
                return true;
            }
        }
        if draw::hit(&bh, x, y) {
            let p = (frac(bb) * 100.0).round() as u32;
            self.brightness = Some(p);
            // Arrastando: manda no máximo a cada 120 ms (o monitor externo é lento).
            if click || self.bright_sent.is_none_or(|t| t.elapsed() >= Duration::from_millis(120)) {
                self.bright_sent = Some(Instant::now());
                flowapp::set_brightness(p as u8);
            }
            self.dirty = true;
            return true;
        }
        false
    }

    fn click_home(&mut self, x: f32, y: f32) -> bool {
        if !(self.island.kind == Kind::Expanded && self.island.view() == crate::island::Tab::Home) {
            return false;
        }
        let l = draw::home_layout(self.body_shape(), self.scale, self.island.timer.is_some());
        if self.island.stopwatches.len() < crate::island::MAX_STOPWATCHES && draw::hit(&l.stopwatch, x, y) {
            if self.island.add_stopwatch(Instant::now()) {
                log::info!("cronômetro iniciado ({} rodando)", self.island.stopwatches.len());
            }
            self.dirty = true;
            return true;
        }
        if self.island.timer.is_some() {
            if draw::hit(&l.cancel, x, y) {
                log::info!("temporizador cancelado");
                self.island.timer = None;
                self.sync_desktop_info();
                self.dirty = true;
                return true;
            }
            return false;
        }
        for (r, m) in l.presets.iter().zip(draw::TIMER_PRESETS) {
            if draw::hit(r, x, y) {
                self.start_timer(m);
                return true;
            }
        }
        false
    }

    /// Clique numa linha de atividade da ilha aberta: fixa/solta; o × fecha o cronômetro.
    fn click_activities(&mut self, x: f32, y: f32) -> bool {
        if self.island.kind != Kind::Expanded || self.island.agents_panel || !matches!(self.island.view(), crate::island::Tab::Music | crate::island::Tab::Home) {
            return false;
        }
        let shape = self.body_shape();
        for (key, row, close) in draw::activity_rows(&self.island, shape, self.scale) {
            if let (Some(c), crate::island::ActKey::Stopwatch(id)) = (close, key) {
                if draw::hit(&c, x, y) {
                    self.island.remove_stopwatch(id);
                    self.dirty = true;
                    return true;
                }
            }
            if draw::hit(&row, x, y) && key == crate::island::ActKey::Agents {
                self.island.agents_panel = true;
                self.island.agents_page = 0;
                self.dirty = true;
                return true;
            }
            if draw::hit(&row, x, y) {
                self.island.toggle_pin(key);
                log::info!("ilha: atividade {} ", if self.island.pin.is_some() { "fixada" } else { "solta" });
                self.dirty = true;
                return true;
            }
        }
        false
    }

    fn start_timer(&mut self, minutes: u32) {
        let d = Duration::from_secs(minutes as u64 * 60);
        log::info!("temporizador: {minutes} min");
        self.timer_minutes = minutes;
        self.island.timer = Some((Instant::now() + d, d));
        self.island.timer_label = "Temporizador";
        self.pomo_timer = false;
        self.sync_desktop_info();
        self.dirty = true;
    }

    /// Clique na ilha aberta com música: botões, barra de progresso, capa/título.
    fn click_media(&mut self, x: f32, y: f32) -> bool {
        if !(self.island.kind == Kind::Expanded && self.island.view() == crate::island::Tab::Music) {
            return false;
        }
        let l = draw::media_layout(self.body_shape(), self.scale);
        // Etiqueta ao lado do volume: a barra mexe no PC todo ou só no player.
        if self.player_vol.is_some() && draw::hit(&l.vol_app, x, y) {
            self.toggle_preference("player_volume_app", false);
            self.save_settings();
            self.refresh_player_vol(true);
            self.dirty = true;
            return true;
        }
        if self.settings.get_bool("player_volume_app", false) && self.player_vol.is_some() {
            if draw::hit(&l.vol_icon, x, y) {
                let mute = self.player_vol.as_ref().is_some_and(|p| p.2);
                self.set_player_vol(None, Some(!mute));
                return true;
            }
            if draw::hit(&l.vol_hit, x, y) {
                self.set_player_vol(Some(((x - l.vol_bar.left) / (l.vol_bar.right - l.vol_bar.left)).clamp(0.0, 1.0)), None);
                return true;
            }
        }
        if self.click_media_controls(&l, x, y) {
            self.dirty = true;
            return true;
        }
        // Volume: o ícone liga/desliga o mudo; a barra muda o nível.
        if let Some(v) = &self.volume {
            if draw::hit(&l.vol_icon, x, y) {
                if let Some((_, mute)) = v.get() {
                    v.set_mute(!mute);
                }
                self.dirty = true;
                return true;
            }
            if draw::hit(&l.vol_hit, x, y) {
                let f = ((x - l.vol_bar.left) / (l.vol_bar.right - l.vol_bar.left)).clamp(0.0, 1.0);
                v.set(f);
                if v.get().is_some_and(|(_, m)| m) {
                    v.set_mute(false);
                }
                self.dirty = true;
                return true;
            }
        }
        // Barra de progresso: pula para o ponto clicado.
        if draw::hit(&l.bar_hit, x, y) && self.media_info.as_ref().is_some_and(|i| i.duration.as_secs() > 0) {
            self.seek_to_frac(((x - l.bar.left) / (l.bar.right - l.bar.left)).clamp(0.0, 1.0));
            return true;
        }
        // Capa ou título: traz o player para a frente.
        let title_area = draw::rect(l.title.left, l.title.top, l.title.right - l.title.left, l.source.bottom - l.title.top);
        if draw::hit(&l.art, x, y) || draw::hit(&title_area, x, y) {
            if let Some(info) = &self.media_info {
                crate::player::bring_to_front(&info.app_id, &info.title);
            }
            return true;
        }
        let cmd = if draw::hit(&l.play, x, y) {
            Some(Command::PlayPause)
        } else if draw::hit(&l.next, x, y) {
            Some(Command::Next)
        } else if draw::hit(&l.prev, x, y) {
            Some(Command::Prev)
        } else {
            None
        };
        if let (Some(c), Some(m)) = (cmd, &self.media) {
            m.send(c);
            return true;
        }
        false
    }

    /// Fileira de baixo do player e pontinhos dos players.
    fn click_media_controls(&mut self, l: &draw::MediaLayout, x: f32, y: f32) -> bool {
        if self.players.len() > 1 {
            if let Some(i) = (0..self.players.len().min(6)).find(|&i| draw::hit(&l.dot(i, self.scale), x, y)) {
                if let Some(m) = &self.media {
                    m.select(&self.players[i].app_id);
                }
                for (k, p) in self.players.iter_mut().enumerate() {
                    p.current = k == i;
                }
                return true;
            }
        }
        let Some(m) = &self.media else { return false };
        if draw::hit(&l.shuffle, x, y) {
            if let Some(info) = &mut self.media_info {
                if let Some(on) = info.shuffle {
                    info.shuffle = Some(!on);
                    m.send(Command::Shuffle(!on));
                }
            }
            return true;
        }
        if draw::hit(&l.repeat, x, y) {
            if let Some(info) = &mut self.media_info {
                if let Some(r) = info.repeat {
                    // Desligado → a lista → esta música → desligado.
                    let next = match r {
                        0 => 2,
                        2 => 1,
                        _ => 0,
                    };
                    info.repeat = Some(next);
                    m.send(Command::Repeat(next));
                }
            }
            return true;
        }
        if draw::hit(&l.back10, x, y) {
            self.seek_by(-10.0);
            return true;
        }
        if draw::hit(&l.fwd10, x, y) {
            self.seek_by(10.0);
            return true;
        }
        if draw::hit(&l.rate, x, y) {
            if let Some(info) = &mut self.media_info {
                if let Some(r) = info.rate {
                    const RATES: [f64; 5] = [1.0, 1.25, 1.5, 2.0, 0.75];
                    let i = RATES.iter().position(|v| (v - r).abs() < 0.05).map_or(0, |i| (i + 1) % RATES.len());
                    info.rate = Some(RATES[i]);
                    m.send(Command::Rate(RATES[i]));
                }
            }
            return true;
        }
        if draw::hit(&l.sleep, x, y) {
            self.cycle_sleep();
            return true;
        }
        if draw::hit(&l.output, x, y) {
            // Abre a aba de saídas de som (alto-falante, fone, Bluetooth...).
            self.island.set_tab(crate::island::Tab::Audio);
            self.audio_outs = vitral_system::audio::outputs();
            self.island.tab_rows = self.tab_list().len();
            return true;
        }
        if draw::hit(&l.mini, x, y) {
            self.toggle_mini(None);
            return true;
        }
        false
    }

    /// Pula `secs` segundos (negativo volta) na música.
    fn seek_by(&mut self, secs: f32) {
        let (Some(info), Some(m)) = (&mut self.media_info, &self.media) else { return };
        if !info.can_seek || info.duration.as_secs() == 0 {
            return;
        }
        let now = info.position_now().as_secs_f32();
        let to = Duration::from_secs_f32((now + secs).clamp(0.0, info.duration.as_secs_f32() - 1.0).max(0.0));
        m.send(Command::Seek(to));
        info.position = to;
        info.position_at = Some(Instant::now());
        self.dirty = true;
        crate::miniplayer::invalidate();
    }

    /// Relê o volume do programa que toca (no mixer do Windows). No máximo a cada 4 s.
    fn refresh_player_vol(&mut self, force: bool) {
        let Some(id) = self.media_info.as_ref().map(|i| i.app_id.clone()).filter(|i| !i.is_empty()) else {
            self.player_vol = None;
            return;
        };
        if !force && self.player_vol_at.as_ref().is_some_and(|(t, k)| *k == id && t.elapsed() < Duration::from_secs(4)) {
            return;
        }
        self.player_vol_at = Some((Instant::now(), id.clone()));
        self.player_vol = vitral_system::audio::app_volumes().into_iter().find(|a| !a.key.is_empty() && audio_matches(&a.key, &id)).map(|a| (a.key, a.volume, a.muted));
    }

    /// Muda o volume (e/ou o mudo) só do programa que toca.
    fn set_player_vol(&mut self, level: Option<f32>, mute: Option<bool>) {
        let Some((key, lv, mt)) = &mut self.player_vol else { return };
        vitral_system::audio::set_app(key, level, mute);
        if let Some(x) = level {
            *lv = x.clamp(0.0, 1.0);
            if x > 0.0 {
                *mt = false;
            }
        }
        if let Some(m) = mute {
            *mt = m;
        }
        self.dirty = true;
    }

    /// Timer para dormir: desligado → 15 → 30 → 60 min → fim da faixa → desligado.
    fn cycle_sleep(&mut self) {
        self.stop_sleep_fade();
        let next = self.sleep.as_ref().map_or(0, |s| s.preset + 1);
        let now = Instant::now();
        let mode = match next {
            0 => Some(SleepMode::At(now + Duration::from_secs(15 * 60))),
            1 => Some(SleepMode::At(now + Duration::from_secs(30 * 60))),
            2 => Some(SleepMode::At(now + Duration::from_secs(60 * 60))),
            3 => self.media_info.as_ref().map(|i| SleepMode::EndOfTrack(i.title.clone())),
            _ => None,
        };
        self.sleep = mode.map(|mode| SleepTimer { mode, preset: next as u8, fade: None });
        log::info!("timer para dormir: {}", self.sleep_label().unwrap_or_else(|| "desligado".into()));
        unsafe {
            if self.sleep.is_some() {
                let _ = SetTimer(Some(self.hwnd), TIMER_SLEEP, 1000, None);
            } else if self.sleep_restore.is_none() {
                let _ = KillTimer(Some(self.hwnd), TIMER_SLEEP);
            }
        }
    }

    /// Quanto falta no timer para dormir ("28 min", "40 s", "Fim da faixa").
    fn sleep_label(&self) -> Option<String> {
        let s = self.sleep.as_ref()?;
        Some(match &s.mode {
            SleepMode::At(t) => {
                let left = t.saturating_duration_since(Instant::now()).as_secs();
                if left >= 60 { format!("{} min", left.div_ceil(60)) } else { format!("{left} s") }
            }
            SleepMode::EndOfTrack(_) => vitral_core::i18n::tr("Fim da faixa").into_owned(),
        })
    }

    /// Nível agora de quem o timer abaixa (o programa do player, se achado; senão o PC).
    fn sleep_level(&self) -> Option<(f32, Option<String>)> {
        if let Some((key, lv, _)) = &self.player_vol {
            return Some((*lv, Some(key.clone())));
        }
        self.volume.as_ref().and_then(|v| v.get()).map(|(l, _)| (l, None))
    }

    fn set_sleep_level(&mut self, level: f32, key: &Option<String>) {
        match key {
            Some(k) => {
                vitral_system::audio::set_app(k, Some(level), None);
                if let Some(p) = self.player_vol.as_mut().filter(|p| p.0 == *k) {
                    p.1 = level;
                }
            }
            None => {
                if let Some(v) = &self.volume {
                    v.set(level);
                }
            }
        }
    }

    /// Desligou o timer no meio do abaixar: devolve o som como estava.
    fn stop_sleep_fade(&mut self) {
        if let Some((lv, key)) = self.sleep.as_mut().and_then(|s| s.fade.take()) {
            self.set_sleep_level(lv, &key);
        }
    }

    fn sleep_tick(&mut self) {
        let now = Instant::now();
        if let Some((at, lv, key)) = self.sleep_restore.clone() {
            if now >= at {
                self.set_sleep_level(lv, &key);
                self.sleep_restore = None;
            }
        }
        let info = self.media_info.clone();
        let playing = info.as_ref().is_some_and(|i| i.playing);
        let left = match self.sleep.as_ref().map(|s| &s.mode) {
            None => {
                if self.sleep_restore.is_none() {
                    unsafe {
                        let _ = KillTimer(Some(self.hwnd), TIMER_SLEEP);
                    }
                }
                return;
            }
            Some(SleepMode::At(t)) => Some(t.saturating_duration_since(now).as_secs_f32()),
            Some(SleepMode::EndOfTrack(title)) => match &info {
                // Já trocou de música: hora de pausar.
                Some(i) if i.title != *title => Some(0.0),
                Some(i) if i.duration.as_secs() > 0 => Some(i.duration.saturating_sub(i.position_now()).as_secs_f32()),
                _ => None,
            },
        };
        let Some(left) = left else { return };
        if left < 0.5 {
            if playing {
                if let Some(m) = &self.media {
                    m.send(Command::PlayPause);
                }
            }
            let fade = self.sleep.take().and_then(|s| s.fade);
            if let Some((lv, key)) = fade {
                // Devolve o volume depois que a música parou (para a próxima vez não começar mudo).
                self.sleep_restore = Some((now + Duration::from_millis(1500), lv, key));
            }
            log::info!("timer para dormir: música pausada");
            let text = vitral_core::i18n::tr("Música pausada. Boa noite!").into_owned();
            self.island.show_popup(Popup::Agent { name: "Timer para dormir".into(), working: false, text }, now);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_SLEEP, 500, None);
            }
        } else if left <= SLEEP_FADE && playing {
            if self.sleep.as_ref().is_some_and(|s| s.fade.is_none()) {
                let lvl = self.sleep_level();
                if let (Some(s), Some(l)) = (self.sleep.as_mut(), lvl) {
                    s.fade = Some(l);
                }
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_SLEEP, 200, None);
                }
            }
            if let Some((lv, key)) = self.sleep.as_ref().and_then(|s| s.fade.clone()) {
                self.set_sleep_level(lv * (left / SLEEP_FADE).clamp(0.0, 1.0), &key);
            }
        }
        if self.island.kind == Kind::Expanded && self.island.view() == crate::island::Tab::Music {
            self.dirty = true;
        }
    }

    /// Liga as teclas do player só enquanto o mouse está sobre a ilha aberta com música.
    fn sync_media_keys(&mut self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
        let want = self.island.kind == Kind::Expanded
            && self.island.view() == crate::island::Tab::Music
            && self.island.has_media
            && self.cursor.is_some()
            && !self.note_focus
            && self.media.is_some();
        if want == self.media_keys {
            return;
        }
        self.media_keys = want;
        const KEYS: [u32; 5] = [0x20, 0x25, 0x27, 0x26, 0x28];
        unsafe {
            for (i, vk) in KEYS.iter().enumerate() {
                let id = HK_MEDIA + i as i32;
                if want {
                    let _ = RegisterHotKey(Some(self.hwnd), id, MOD_NOREPEAT, *vk);
                } else {
                    let _ = UnregisterHotKey(Some(self.hwnd), id);
                }
            }
        }
    }

    /// Espaço toca/pausa, ← → trocam de música, ↑ ↓ mudam o volume.
    fn media_key(&mut self, k: i32) {
        let Some(m) = &self.media else { return };
        match k {
            0 => m.send(Command::PlayPause),
            1 => m.send(Command::Prev),
            2 => m.send(Command::Next),
            _ => {
                let step = if k == 3 { 0.05 } else { -0.05 };
                if self.settings.get_bool("player_volume_app", false) && self.player_vol.is_some() {
                    let lv = self.player_vol.as_ref().map_or(1.0, |p| p.1);
                    self.set_player_vol(Some((lv + step).clamp(0.0, 1.0)), None);
                } else if let Some(v) = &self.volume {
                    if let Some((lv, _)) = v.get() {
                        v.set((lv + step).clamp(0.0, 1.0));
                    }
                }
            }
        }
        self.dirty = true;
    }

    /// Abre (perto de `at`, ou onde estava) ou fecha o mini player.
    fn toggle_mini(&mut self, at: Option<POINT>) {
        if crate::miniplayer::is_open() {
            if at.is_none() {
                crate::miniplayer::close();
                self.sync_regions();
            }
            return;
        }
        let Some(g) = &self.gfx else { return };
        let saved = if at.is_none() {
            self.settings.get("mini_player_pos").and_then(|v| {
                let (a, b) = v.split_once(',')?;
                Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
            })
        } else {
            None
        };
        let at = at.unwrap_or_else(|| {
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
            }
            POINT { x: p.x, y: p.y + 140 }
        });
        if let Err(e) = crate::miniplayer::open(&g.gpu, self.hwnd, self.opts.prints, at, saved) {
            log::warn!("mini player: não deu para abrir ({e})");
        }
        self.sync_regions();
        self.dirty = true;
    }

    fn mini_frame(&mut self) {
        let Some(g) = &self.gfx else { return };
        let view = self.media_info.as_ref().map(|i| crate::miniplayer::View {
            title: i.title.clone(),
            artist: i.artist.clone(),
            playing: i.playing,
            can_prev: i.can_prev,
            can_next: i.can_next,
            frac: (i.duration.as_secs() > 0).then(|| i.position_now().as_secs_f32() / i.duration.as_secs_f32()),
            total: i.duration,
            accent: self.accent_shown,
            art: g.art.as_ref().map(|(_, b, _)| b.clone()),
        });
        crate::miniplayer::frame(&g.gpu, self.capture.as_ref(), self.quality, view.as_ref());
    }

    fn on_mini(&mut self, o: crate::miniplayer::Out) {
        use crate::miniplayer::Out;
        match o {
            Out::PlayPause | Out::Next | Out::Prev => {
                if let Some(m) = &self.media {
                    m.send(match o {
                        Out::PlayPause => Command::PlayPause,
                        Out::Next => Command::Next,
                        _ => Command::Prev,
                    });
                }
            }
            Out::Seek(f) => {
                self.seek_to_frac(f);
                crate::miniplayer::invalidate();
            }
            Out::Focus => {
                if let Some(info) = &self.media_info {
                    crate::player::bring_to_front(&info.app_id, &info.title);
                }
            }
            Out::Moved(x, y) => {
                self.settings.set("mini_player_pos", &format!("{x},{y}"));
                self.save_settings();
                self.sync_regions();
            }
            Out::Closed => self.sync_regions(),
        }
        self.dirty = true;
    }

    fn click_agents(&mut self, x: f32, y: f32) -> bool {
        let shape = self.island.visible(self.win_size().0, self.scale);
        if self.island.agents_panel {
            let [back, previous, next] = draw::agent_nav(shape, self.scale);
            if draw::hit(&back, x, y) {
                self.island.agents_panel = false;
            } else if draw::hit(&previous, x, y) {
                self.page_agents(false);
            } else if draw::hit(&next, x, y) {
                self.page_agents(true);
            }
            self.dirty = true;
            return true;
        }
        if draw::agent_button(&self.island, self.body_shape(), self.scale).is_some_and(|r| draw::hit(&r, x, y)) {
            self.island.agents_panel = true;
            self.island.agents_page = 0;
            self.dirty = true;
            return true;
        }
        false
    }

    fn page_agents(&mut self, next: bool) {
        let page = self.island.agents_page;
        self.island.agents_page = if next { (page + 1).min(self.agents.list().len().saturating_sub(1) / island::AGENT_PAGE) } else { page.saturating_sub(1) };
        self.dirty = true;
    }

    /// Mensagem de um agente de IA (vinda de `vitral.exe --agente ...`).
    pub fn on_agent(&mut self, name: &str, state: &str, text: &str, project: &str, session: &str) {
        use crate::agents::State;
        let now = Instant::now();
        let state = State::parse(state, text);
        let changed = self.agents.update(name, project, session, state, now);
        if changed {
            log::info!("agente {name}: {}", state.label());
            let text = if text.is_empty() { state.label().to_string() } else { text.chars().take(200).collect() };
            self.island.show_popup(Popup::Agent { name: name.chars().take(90).collect(), working: state == State::Working, text }, now);
        }
        self.agents_changed();
        if changed && state == State::Done {
            self.flow_event(crate::flow::Trigger::Agent, Payload::Agent(name.chars().take(90).collect()));
        }
    }

    /// Agente trabalhando: o PC não dorme sozinho (a tela pode apagar). Agente esquecido há 3 h sai.
    fn agents_changed(&mut self) {
        let (working, waiting) = self.agents.counts();
        let busy = working > 0 && self.settings.get_bool("agentes_manter_acordado", true);
        if busy != self.keep_awake {
            self.keep_awake = busy;
            self.apply_execution_state();
            log::info!("{}", if busy { "agente trabalhando: o PC não vai dormir sozinho" } else { "sem agentes: o PC volta a poder dormir" });
        }
        self.island.agents_working = working;
        self.island.agents_waiting = waiting;
        self.island.agents_shown = self.agents.list().len();
        self.island.agents_page = self.island.agents_page.min(self.island.agents_shown.saturating_sub(1) / island::AGENT_PAGE);
        self.dirty = true;
    }

    /// Estados forçados para demonstração e fotos de tela.
    fn demo(&mut self, what: &str) {
        let now = Instant::now() + Duration::from_secs(3600);
        match what {
            "aberta" => self.island.pinned = true,
            "configuracoes" => self.open_preferences(),
            "configuracoes-diagnostico" => {
                self.open_preferences();
                crate::preferences::show_page("Diagnóstico");
            }
            "explorador" | "explorador-grade" | "explorador-inicio" | "explorador-menu" => {
                if what == "explorador-grade" {
                    self.settings.set_bool("explorador_grade", true);
                }
                self.settings.set("explorador_tamanho", "1060,680");
                self.open_explorer((what != "explorador-inicio").then(|| PathBuf::from(if what == "explorador-grade" { r"C:\Windows\Web\4K\Wallpaper\Windows" } else { r"C:\Windows" })));
                if let (true, Some(h)) = (what == "explorador-menu", crate::explorer::hwnd()) {
                    let h = h.0 as isize;
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(1200));
                        unsafe {
                            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_RBUTTONDOWN, WPARAM(0), LPARAM(600 | (250 << 16)));
                            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_RBUTTONUP, WPARAM(0), LPARAM(600 | (250 << 16)));
                        }
                    });
                }
            }
            "mini-player" => {
                self.media_info = Some(vitral_media::MediaInfo {
                    title: "Música de exemplo".into(),
                    artist: "Artista".into(),
                    playing: true,
                    can_prev: true,
                    can_next: true,
                    duration: Duration::from_secs(225),
                    position: Duration::from_secs(83),
                    position_at: Some(Instant::now()),
                    ..Default::default()
                });
                self.toggle_mini(None);
                crate::miniplayer::demo_drag(0.62);
            }
            "estresse-monitores" => {
                self.start_topbar();
                self.flow_on = false;
                self.toggle_mini(None);
                self.stress = Some(Stress { step: 0, fail_next: 0, home: self.hmon, dock: self.dock.is_some(), bar: self.topbar.is_some(), handles: None, worst_ms: 0 });
                unsafe {
                    let _ = SetTimer(Some(self.hwnd), TIMER_STRESS, 700, None);
                }
            }
            "conversor" | "conversor-ilha" | "conversor-pronto" | "conversor-erro" => {
                // Uma imagem do Windows, no meio do monitor principal.
                let img = std::env::var_os("VITRAL_DEMO_ARQUIVO").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows\Web\Screen\img100.jpg"));
                use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
                let area = crate::sys::monitor_info(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }).rcWork;
                let at = POINT { x: (area.left + area.right) / 2, y: (area.top + area.bottom) / 2 };
                self.open_converter(vec![img], at, what == "conversor-ilha", false);
                crate::convwheel::demo(1);
                if what == "conversor-pronto" || what == "conversor-erro" {
                    crate::convwheel::demo_end(what == "conversor-pronto");
                }
            }
            "agentes" => {
                let now = Instant::now();
                use crate::agents::State;
                self.agents.update("Codex", "VitralNT", "demo-1", State::Working, now - Duration::from_secs(240));
                self.agents.update("Claude Code", "Loja", "demo-2", State::Waiting, now - Duration::from_secs(120));
                self.agents.update("Codex", "Site", "demo-3", State::Working, now - Duration::from_secs(60));
                self.agents.update("Gemini", "Catálogo", "demo-4", State::Done, now);
                self.island.agents_working = 2;
                self.island.agents_waiting = 1;
                self.island.agents_shown = 4;
                self.island.agents_panel = true;
            }
            "barra-controles" | "barra-central" | "barra-som" | "barra-energia" | "barra-ias" | "barra-calendario" | "barra-agenda" | "barra-clima" | "barra-foco" | "barra-tarefas" | "barra-notas" | "barra-lembretes" | "barra-redes" | "barra-aparelhos" => {
                let (kind, tab) = match what {
                    "barra-controles" => (topbar::PanelKind::Net, 0),
                    "barra-central" => (topbar::PanelKind::Control, 0),
                    "barra-redes" => (topbar::PanelKind::Net, 1),
                    "barra-aparelhos" => (topbar::PanelKind::Control, 2),
                    "barra-som" => (topbar::PanelKind::Sound, 0),
                    "barra-energia" => (topbar::PanelKind::Power, 0),
                    "barra-ias" => (topbar::PanelKind::Ai, 0),
                    "barra-calendario" => (topbar::PanelKind::Calendar, 0),
                    "barra-agenda" => (topbar::PanelKind::Calendar, 1),
                    "barra-clima" => (topbar::PanelKind::Weather, 0),
                    "barra-foco" => (topbar::PanelKind::Focus, 0),
                    "barra-tarefas" => (topbar::PanelKind::Focus, 1),
                    "barra-notas" => (topbar::PanelKind::Focus, 2),
                    _ => (topbar::PanelKind::Focus, 3),
                };
                if let Some(p) = &mut self.prod {
                    p.demo_data();
                }
                if what == "barra-foco" {
                    self.sync_pomodoro();
                }
                if let (Some(b), Some(g)) = (&mut self.topbar, &self.gfx) {
                    b.demo_panel(&g.gpu, kind, tab);
                }
            }
            "dock-todos-os-apps" => {
                // A lista de apps chega de outro thread; a grade se redesenha quando ela chega.
                if self.search.is_none() {
                    self.search = Some(crate::launcher::SearchData::load());
                }
                self.toggle_launcher(crate::launcher::Mode::Apps);
            }
            // Sem cidade: o convite do clima na barra e no painel.
            "barra-cidade" | "barra-cidade-painel" => {
                if let Some(p) = &mut self.prod {
                    p.demo_need_city();
                }
                if let (Some(b), Some(g), true) = (&mut self.topbar, &self.gfx, what == "barra-cidade-painel") {
                    b.demo_panel(&g.gpu, topbar::PanelKind::Weather, 0);
                }
            }
            "dock-falha" => crate::apps::launch("C:\\VitralNT-teste\\nao-existe.exe"),
            "dock-lupa" => {
                if let Some(d) = &mut self.dock {
                    d.demo_hover(0.42);
                }
            }
            "temporizador" => {
                self.start_timer(25);
                self.island.timer = Some((Instant::now() + Duration::from_secs(17 * 60 + 42), Duration::from_secs(25 * 60)));
            }
            "temporizador-aberta" => {
                self.start_timer(25);
                self.island.timer = Some((Instant::now() + Duration::from_secs(17 * 60 + 42), Duration::from_secs(25 * 60)));
                self.agents.update("Claude Code", "VitralNT", "", crate::agents::State::Working, Instant::now() - Duration::from_secs(4 * 60));
                self.island.agents_working = 1;
                self.island.agents_shown = 1;
                self.island.pinned = true;
            }
            "temporizador-curto" => {
                // Teste: termina em 3 s (mostra o aviso de fim).
                self.start_timer(1);
                self.island.timer = Some((Instant::now() + Duration::from_secs(3), Duration::from_secs(60)));
            }
            "bateria" => self.island.show_popup(Popup::Battery { percent: 76, charging: true, low: false }, now),
            "bateria-fraca" => self.island.show_popup(Popup::Battery { percent: 9, charging: false, low: true }, now),
            "fim-temporizador" => self.island.show_popup(Popup::TimerDone { minutes: 25 }, now),
            "chamada" => self.island.call = Some((now - Duration::from_secs(754), "Discord".into())),
            "lembrete" => self.island.show_popup(Popup::Reminder { text: "Tomar o remédio".into(), items: vec!["Tomar o remédio".into()] }, now),
            "microfone-mudo" => {
                self.island.mic_muted = true;
                self.island.show_popup(Popup::Mic { muted: true, name: "Microfone USB".into() }, now);
            }
            "aviso-app" | "microfone-app" => {
                // Aviso inventado, com o ícone do Bloco de Notas.
                let mic = what == "microfone-app";
                let from = Some(crate::apps::AppRef::from_launch("C:\\Windows\\System32\\notepad.exe"));
                let n = crate::toasts::Notification { app: "Bloco de Notas".into(), title: "Ana".into(), body: "Chego em 10 min, pode pedir o café.".into(), mic, from };
                let icon = self.notice_icon(&n);
                self.island.show_popup(if mic {
                    Popup::Notice { app: String::new(), title: crate::text::trf("{} está usando o microfone", &n.app), body: String::new(), mic, icon }
                } else {
                    Popup::Notice { app: n.app, title: n.title, body: n.body, mic, icon }
                }, now);
            }
            "barra-borda" => {
                if let Some(b) = &mut self.topbar {
                    b.demo_edge();
                }
            }
            "barra-versao" => {
                if let Some(b) = &mut self.topbar {
                    b.new_version = Some("9.9.9".into());
                    b.dirty = true;
                }
            }
            "notch" => {
                self.island.notch = true;
            }
            "musica" | "musica-aberta" => {
                // Música e letra inventadas, só para demonstração.
                self.media_info = Some(MediaInfo {
                    title: "Manhã de Vidro".into(),
                    artist: "Banda Exemplo".into(),
                    album: "Demonstração".into(),
                    source: "Spotify".into(),
                    app_id: "Spotify.exe".into(),
                    playing: true,
                    can_prev: true,
                    can_next: true,
                    can_seek: true,
                    shuffle: Some(true),
                    repeat: Some(0),
                    rate: Some(1.0),
                    position: Duration::from_secs(64),
                    duration: Duration::from_secs(215),
                    position_at: Some(Instant::now()),
                });
                self.lyrics = Some(Arc::new(Lyrics::parse(
                    "[00:58.00] A luz atravessa a janela\n[01:03.00] e pinta a parede de azul\n[01:09.00] o café esfria na mesa\n[01:15.00] e a cidade acorda devagar\n",
                )));
                self.lyrics_for = self.media_info.as_ref().map(|i| (i.title.clone(), i.artist.clone()));
                self.island.has_lyrics = true;
                self.island.set_media(true, true, Instant::now());
                if what == "musica-aberta" {
                    self.island.pinned = true;
                }
            }
            "volume" => self.island.show_popup(Popup::Volume { level: 0.62, muted: false }, now),
            "brilho" => self.island.show_popup(Popup::Brightness { level: 0.8 }, now),
            "fone" => self.island.show_popup(
                Popup::Device { name: "Fones de ouvido".into(), battery: Some(80), connected: true },
                now,
            ),
            "agente" => self.island.show_popup(
                Popup::Agent { name: "Claude Code".into(), working: false, text: "terminou a tarefa".into() },
                now,
            ),
            _ => {}
        }
    }

    fn show_menu(&mut self) {
        watchdog::busy(watchdog::Ui::Menu);
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            let Ok(sub) = CreatePopupMenu() else { return };
            for (i, q) in [Quality::Baixo, Quality::Medio, Quality::Alto, Quality::Economia].into_iter().enumerate() {
                let flags = if q == self.quality { MF_STRING | MF_CHECKED } else { MF_STRING };
                let _ = AppendMenuW(sub, flags, CMD_Q_BASE + i, &crate::text::tw(&q.label()));
            }
            let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw("Qualidade do vidro"));
            let check = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
            if let Ok(shape) = CreatePopupMenu() {
                let _ = AppendMenuW(shape, check(self.island.notch), CMD_SHAPE_NOTCH, &crate::text::tw("Notch (colada no topo da tela)"));
                let _ = AppendMenuW(shape, check(!self.island.notch), CMD_SHAPE_ISLAND, &crate::text::tw("Ilha flutuante (opcional)"));
                let _ = AppendMenuW(menu, MF_POPUP, shape.0 as usize, &crate::text::tw("Formato"));
            }
            if let Ok(tm) = CreatePopupMenu() {
                let cur = self.settings.get("tema").unwrap_or("vidro_liquido").to_string();
                for (i, t) in crate::appearance::Theme::ALL.iter().enumerate() {
                    let _ = AppendMenuW(tm, check(cur == t.key()), CMD_THEME_BASE + i, &crate::text::tw(t.label()));
                }
                let _ = AppendMenuW(tm, MF_SEPARATOR, 0, PCWSTR::null());
                for (i, p) in crate::appearance::PRESETS.iter().enumerate() {
                    let _ = AppendMenuW(tm, check(cur == format!("pronto:{}", p.0)), CMD_THEME_BASE + 5 + i, &windows_core::HSTRING::from(p.1));
                }
                let installed = crate::appearance::installed_themes();
                if !installed.is_empty() {
                    let _ = AppendMenuW(tm, MF_SEPARATOR, 0, PCWSTR::null());
                }
                for (i, n) in installed.iter().enumerate().take(17) {
                    let _ = AppendMenuW(tm, check(cur == format!("pacote:{n}")), CMD_THEME_BASE + 13 + i, &windows_core::HSTRING::from(n.replace('&', "&&")));
                }
                let _ = AppendMenuW(tm, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(tm, MF_STRING, CMD_THEME_FOLDER, &crate::text::tw("Abrir a pasta dos temas…"));
                let _ = AppendMenuW(menu, MF_POPUP, tm.0 as usize, &crate::text::tw("Tema"));
            }
            if let Ok(place) = CreatePopupMenu() {
                for (i, p) in island::Pos::ALL.iter().enumerate() {
                    let _ = AppendMenuW(place, check(*p == self.island.pos), CMD_POS_BASE + i, &crate::text::tw(p.label()));
                }
                let _ = AppendMenuW(menu, MF_POPUP, place.0 as usize, &crate::text::tw("Posição"));
            }
            if let Ok(size) = CreatePopupMenu() {
                for (i, (label, k, _)) in SIZES.iter().enumerate() {
                    let _ = AppendMenuW(size, check((self.size_k - k).abs() < 0.001), CMD_SIZE_BASE + i, &crate::text::tw(&*label));
                }
                let _ = AppendMenuW(menu, MF_POPUP, size.0 as usize, &crate::text::tw("Tamanho"));
            }
            if let Ok(open) = CreatePopupMenu() {
                let _ = AppendMenuW(open, check(!self.island.open_on_click_only), CMD_OPEN_HOVER, &crate::text::tw("Ao parar o mouse em cima"));
                let _ = AppendMenuW(open, check(self.island.open_on_click_only), CMD_OPEN_CLICK, &crate::text::tw("Só ao clicar"));
                let _ = AppendMenuW(menu, MF_POPUP, open.0 as usize, &crate::text::tw("Abrir a ilha"));
            }
            let all = sys::monitors();
            if all.len() > 1 {
                if let Ok(mons) = CreatePopupMenu() {
                    let saved = self.settings.get("monitor").and_then(|v| v.parse::<usize>().ok());
                    let follow = self.settings.get("monitor") == Some("mouse");
                    let _ = AppendMenuW(mons, check(saved.is_none() && !follow), CMD_MON_PRIMARY, &crate::text::tw("Monitor principal"));
                    let _ = AppendMenuW(mons, check(follow), CMD_MON_FOLLOW, &crate::text::tw("Seguir o mouse"));
                    for (i, h) in all.iter().enumerate().take(8) {
                        let m = sys::monitor_info(*h).rcMonitor;
                        let label = format!("Monitor {} ({}×{})", i + 1, m.right - m.left, m.bottom - m.top);
                        let _ = AppendMenuW(mons, check(saved == Some(i + 1)), CMD_MON_BASE + i, &crate::text::tw(&label));
                    }
                    let _ = AppendMenuW(menu, MF_POPUP, mons.0 as usize, &crate::text::tw("Monitor"));
                }
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let sf = if self.island.slim_idle { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, sf, CMD_SLIM, &crate::text::tw("Discreta quando parada (só uma linha fina)"));
            let bf = if self.bars_on { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, bf, CMD_BARS, &crate::text::tw("Barrinhas que dançam com o som"));
            let lf = if self.lyrics_on { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, lf, CMD_LYRICS, &crate::text::tw("Letras das músicas (busca no LRCLIB pela internet)"));
            let af = if self.settings.get_bool("abrir_com_windows", true) { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, af, CMD_AUTOSTART, &crate::text::tw("Abrir com o Windows"));
            let df = if self.dock.is_some() { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, df, CMD_DOCK, &crate::text::tw("Dock (barra de apps embaixo)"));
            let tf = if self.topbar.is_some() { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, tf, CMD_BAR, &crate::text::tw("Barra superior (relógio, bandeja, Wi-Fi, som)"));
            let pf = if self.print_visible { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, pf, CMD_PRINT, &crate::text::tw("Aparecer nos prints"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, CMD_PREFERENCES, &crate::text::tw("Configurações do VitralNT\tCtrl+Alt+Shift+S"));
            crate::menu::set_icon(menu, CMD_PREFERENCES, '\u{E713}');
            let _ = AppendMenuW(menu, MF_STRING, CMD_HIDE, &crate::text::tw("Esconder a ilha\tCtrl+Alt+Shift+I"));
            crate::menu::set_icon(menu, CMD_HIDE, '\u{ED1A}');
            let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, &crate::text::tw("Sair do VitralNT\tCtrl+Alt+Shift+Q"));
            crate::menu::set_icon(menu, CMD_QUIT, '\u{E7E8}');
            if let Ok(pc) = CreatePopupMenu() {
                let _ = AppendMenuW(pc, MF_STRING, CMD_PC_SLEEP, &crate::text::tw("Suspender"));
                crate::menu::set_icon(pc, CMD_PC_SLEEP, '\u{E708}');
                let _ = AppendMenuW(pc, MF_STRING, CMD_PC_RESTART, &crate::text::tw("Reiniciar"));
                crate::menu::set_icon(pc, CMD_PC_RESTART, '\u{E777}');
                let _ = AppendMenuW(pc, MF_STRING, CMD_PC_SHUTDOWN, &crate::text::tw("Desligar"));
                crate::menu::set_icon(pc, CMD_PC_SHUTDOWN, '\u{E7E8}');
                let _ = AppendMenuW(menu, MF_POPUP, pc.0 as usize, &crate::text::tw("Desligar o PC"));
            }
            // O menu abre logo abaixo da ilha (na mesma direção do mouse), nunca por cima dela.
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let (w, _) = self.win_size();
            let vis = self.island.visible(w, self.scale);
            let below = self.win_rect.top + (vis.y + vis.h).ceil() as i32 + 6;
            let r = self.win_rect;
            if p.x < r.left || p.x >= r.right || p.y < r.top || p.y >= r.bottom {
                p.x = r.left + (vis.x + vis.w * 0.5) as i32;
            }
            let y = p.y.max(below);
            self.menu_open = true;
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = crate::menu::track(menu, TPM_RIGHTBUTTON | TPM_CENTERALIGN | TPM_TOPALIGN, p.x, y, self.hwnd);
            self.menu_open = false;
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            self.on_command(cmd);
        }
    }

    fn on_command(&mut self, cmd: usize) {
        match cmd {
            CMD_PREFERENCES => self.open_preferences(),
            c if (CMD_Q_BASE..CMD_Q_BASE + 4).contains(&c) => {
                self.quality = [Quality::Baixo, Quality::Medio, Quality::Alto, Quality::Economia][c - CMD_Q_BASE];
                log::info!("qualidade: {}", self.quality.label());
                self.settings.set("qualidade", self.quality.label());
                self.save_settings();
                if let Some(g) = &mut self.gfx {
                    g.glass.release_background();
                }
                self.capture = None;
                self.update_capture();
            }
            CMD_PRINT => {
                self.print_visible = !self.print_visible;
                self.settings.set_bool("aparecer_nos_prints", self.print_visible);
                self.save_settings();
                let aff = if self.print_visible { WDA_NONE } else { WDA_EXCLUDEFROMCAPTURE };
                unsafe {
                    let _ = SetWindowDisplayAffinity(self.hwnd, aff);
                }
                self.update_capture();
            }
            CMD_LYRICS => {
                self.lyrics_on = !self.lyrics_on;
                log::info!("letras {}", if self.lyrics_on { "ligadas" } else { "desligadas" });
                self.settings.set_bool("letras", self.lyrics_on);
                self.save_settings();
                self.lyrics_for = None;
                self.request_lyrics();
            }
            CMD_SLIM => {
                self.island.slim_idle = !self.island.slim_idle;
                self.settings.set_bool("ilha_discreta", self.island.slim_idle);
                self.save_settings();
            }
            CMD_DOCK => {
                let on = self.dock.is_none();
                self.settings.set_bool("dock", on);
                self.save_settings();
                if on {
                    self.start_dock();
                } else {
                    self.turn_off_dock();
                }
            }
            CMD_BAR => {
                let on = self.topbar.is_none();
                self.settings.set_bool("barra_superior", on);
                self.save_settings();
                if on {
                    self.start_topbar();
                } else {
                    self.stop_topbar();
                }
            }
            CMD_AUTOSTART => {
                let on = !self.settings.get_bool("abrir_com_windows", true);
                self.settings.set_bool("abrir_com_windows", on);
                self.save_settings();
                match autostart::set(on) {
                    Ok(()) => log::info!("abrir com o Windows: {}", if on { "ligado" } else { "desligado" }),
                    Err(e) => log::warn!("não deu para mudar \"abrir com o Windows\": {e}"),
                }
            }
            CMD_BARS => {
                self.bars_on = !self.bars_on;
                self.settings.set_bool("barras_animadas", self.bars_on);
                self.save_settings();
            }
            CMD_OPEN_HOVER | CMD_OPEN_CLICK => {
                self.island.open_on_click_only = cmd == CMD_OPEN_CLICK;
                self.settings.set("abrir_com", if cmd == CMD_OPEN_CLICK { "clique" } else { "mouse" });
                self.save_settings();
            }
            c if (CMD_THEME_BASE..CMD_THEME_BASE + 30).contains(&c) => {
                let k = c - CMD_THEME_BASE;
                let key = if k < 5 {
                    crate::appearance::Theme::ALL.get(k).map(|t| t.key().to_string())
                } else if k < 13 {
                    crate::appearance::PRESETS.get(k - 5).map(|p| format!("pronto:{}", p.0))
                } else {
                    crate::appearance::installed_themes().get(k - 13).map(|n| format!("pacote:{n}"))
                };
                if let Some(key) = key {
                    log::info!("tema: {key}");
                    self.settings.set("tema", &key);
                    self.save_settings();
                    crate::appearance::refresh_look(&self.settings);
                    self.redraw_everything();
                    self.sync_preferences();
                }
            }
            CMD_THEME_FOLDER => {
                let dir = crate::appearance::ensure_theme_example();
                crate::apps::launch(&dir.to_string_lossy());
            }
            c if (CMD_POS_BASE..CMD_POS_BASE + island::Pos::ALL.len()).contains(&c) => {
                self.set_island_pos(island::Pos::ALL[c - CMD_POS_BASE]);
            }
            CMD_SHAPE_ISLAND | CMD_SHAPE_NOTCH => {
                self.island.notch = cmd == CMD_SHAPE_NOTCH;
                self.settings.set("formato", if self.island.notch { "notch" } else { "ilha" });
                self.save_settings();
                self.region = None;
            }
            c if (CMD_SIZE_BASE..CMD_SIZE_BASE + SIZES.len()).contains(&c) => {
                let (_, k, key) = SIZES[c - CMD_SIZE_BASE];
                self.size_k = k;
                self.settings.set("tamanho", key);
                self.save_settings();
                self.apply_scale();
            }
            CMD_MON_FOLLOW => {
                self.settings.set("monitor", "mouse");
                self.save_settings();
                self.follow_mouse();
            }
            CMD_MON_PRIMARY => {
                self.settings.set("monitor", "principal");
                self.settings.set(&format!("monitor@{}", crate::deskicons::monitors_key()), "principal");
                self.save_settings();
                self.move_to_monitor(sys::primary_monitor());
            }
            c if (CMD_MON_BASE..CMD_MON_BASE + 8).contains(&c) => {
                let i = c - CMD_MON_BASE;
                if let Some(h) = sys::monitors().get(i).copied() {
                    self.settings.set("monitor", &(i + 1).to_string());
                    self.settings.set(&format!("monitor@{}", crate::deskicons::monitors_key()), &(i + 1).to_string());
                    self.save_settings();
                    self.move_to_monitor(h);
                }
            }
            CMD_HIDE => self.toggle_hidden(),
            CMD_QUIT => unsafe { PostQuitMessage(0) },
            CMD_PC_SLEEP => unsafe {
                log::info!("menu da ilha: suspender o PC");
                let _ = windows::Win32::System::Power::SetSuspendState(0, 0, 0);
            },
            CMD_PC_RESTART | CMD_PC_SHUTDOWN => {
                let args = if cmd == CMD_PC_RESTART { ["/r", "/t", "0"] } else { ["/s", "/t", "0"] };
                log::info!("menu da ilha: shutdown {}", args[0]);
                let _ = std::os::windows::process::CommandExt::creation_flags(&mut std::process::Command::new("shutdown.exe"), 0x0800_0000).args(args).spawn();
            }
            _ => {}
        }
        self.dirty = true;
        self.sync_preferences();
    }

    fn preferences_snapshot(&self) -> crate::preferences::Snapshot {
        use crate::preferences::{Action, Snapshot};
        let state = |on| if on { "Ligado" } else { "Desligado" };
        let flag = |key, default| self.settings.get_bool(key, default);
        let dock_size = dock::ICON_SIZES.iter().find(|x| Some(x.2) == self.settings.get("dock_tamanho")).map_or("Médios", |x| x.0);
        let island_size = SIZES.iter().find(|x| (x.1 - self.size_k).abs() < 0.001).map_or("Normal", |x| x.0);
        let cities_label = {
            let c: Vec<String> = self.widget_cities().iter().map(|c| vitral_core::i18n::tr(c).into_owned()).collect();
            if c.is_empty() { vitral_core::i18n::tr("Escolher").into_owned() } else { c.join(", ") }
        };
        let photo_label = self
            .settings
            .get("widget_fotos")
            .filter(|p| !p.is_empty())
            .and_then(|p| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| vitral_core::i18n::tr("Imagens").into_owned());
        let witem = |i: vitral_desktop::Item| {
            let (key, default) = i.setting();
            self.settings.get_bool(key, default)
        };
        let video_name = self
            .settings
            .get("papel_video")
            .and_then(|p| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "Escolher".into());
        let find_key = if self.search_key.is_empty() { "Sem atalho" } else { self.search_key };
        let theme_name = crate::appearance::theme_name();
        let usage = format!("{:.0} MB", process_stats::memory().private_working_set as f64 / 1048576.0);
        let clip_age = match self.settings.get("historico_apagar_horas").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) {
            0 => "Nunca".to_string(),
            1 => "Depois de 1 hora".to_string(),
            24 => "Depois de 1 dia".to_string(),
            _ => "Depois de 7 dias".to_string(),
        };
        let n_ignored = self.settings.get("historico_ignorar").unwrap_or("").split(',').filter(|s| !s.trim().is_empty()).count();
        let clip_ignored = if n_ignored == 0 { "Nenhum".to_string() } else { n_ignored.to_string() };
        let bar_hidden = topbar::Item::hidden(&self.settings);
        let values = [
            (Action::Contrast, if flag("contraste_alto", false) { "Alto" } else { "Automático" }),
            (Action::Motion, if flag("movimento_reduzido", false) { "Reduzido" } else { "Automático" }),
            (Action::Quality, self.quality.label()),
            (Action::Autostart, state(flag("abrir_com_windows", true))),
            (Action::Shape, if self.island.notch { "Colada ao topo" } else { "Flutuante" }),
            (Action::IslandPos, self.island.pos.label()),
            (Action::Size, island_size),
            (Action::IslandOpen, if self.island.open_on_click_only { "Clique" } else { "Mouse" }),
            (Action::Slim, state(self.island.slim_idle)),
            (Action::IslandActivities, state(self.island_activities)),
            (Action::IslandPriority, self.island.priority.label()),
            (Action::Lyrics, state(self.lyrics_on)),
            (Action::Dock, state(self.dock.is_some())),
            (Action::Magnify, state(flag("dock_ampliacao", true))),
            (Action::MagnifyStyle, if self.settings.get("dock_ampliacao_estilo") == Some("lugar") { "No lugar" } else { "Em onda" }),
            (Action::DockAll, state(flag("dock_todos_monitores", false))),
            (Action::DockFall, match crate::dockweather::Mode::from_key(self.settings.get(crate::dockweather::KEY)) { crate::dockweather::Mode::Off => "Nenhum", m => m.label() }),
            (Action::Genie, state(flag("efeito_genio", true))),
            (Action::Overview, state(flag("visao_janelas", true))),
            (Action::IslandShow, state(!self.user_hidden)),
            (Action::DockNotices, state(flag("avisos_no_dock", true))),
            (Action::GlassEngine, if crate::lightglass::on() { "Leve" } else { "Com refração" }),
            (Action::DemoGenie, "Mostrar"),
            (Action::DemoOverview, "Mostrar"),
            (Action::DemoNotice, "Mostrar"),
            (Action::DemoSnow, "Mostrar"),
            (Action::DemoSearch, "Mostrar"),
            (Action::DemoControl, "Mostrar"),
            (Action::DockKeys, state(flag("dock_alt_numeros", true))),
            (Action::DockSize, dock_size),
            (Action::DockHide, match self.settings.get("dock_ocultar") { Some("nunca") => "Nunca", Some("sempre") => "Sempre", _ => "Quando encostar" }),
            (Action::DockEdge, {
                let e = dock::Edge::from_key(self.settings.get("dock_borda"));
                let bar = self.settings.get("dock_estilo") == Some("barra");
                match (e, bar) {
                    (dock::Edge::Bottom, false) => "Embaixo",
                    (dock::Edge::Bottom, true) => "Embaixo (barra)",
                    (dock::Edge::Left, false) => "À esquerda",
                    (dock::Edge::Left, true) => "À esquerda (barra)",
                    (dock::Edge::Right, false) => "À direita",
                    (dock::Edge::Right, true) => "À direita (barra)",
                    (dock::Edge::Top, false) => "Em cima",
                    (dock::Edge::Top, true) => "Em cima (barra)",
                }
            }),
            (Action::Mini, state(flag("dock_mini_sempre", false))),
            (Action::Google, if !crate::googlebar::installed() { "Não instalado" } else { state(flag(crate::googlebar::KEY, crate::googlebar::DEFAULT)) }),
            (Action::Taskbar, if self.safe_mode || self.dock.is_none() { "Indisponível" } else { state(self.taskbar_hidden) }),
            (Action::Bar, state(self.topbar.is_some())),
            (Action::Floating, state(flag("barra_flutuante", true))),
            (Action::BarMode, topbar::BarMode::from_setting(self.settings.get(topbar::BarMode::KEY)).label()),
            (Action::BarReset, "Voltar"),
            (Action::MicNotice, state(flag("aviso_microfone", true))),
            (Action::Stats, state(flag("barra_cpu_memoria", false))),
            (Action::Tray, state(flag("barra_bandeja", true))),
            (Action::SearchKey, find_key),
            (Action::AltTab, state(flag("alt_tab_vitral", true))),
            (Action::Converter, state(flag("conversor", true))),
            (Action::ExplorerApps, state(flag("menu_explorer_apps", true))),
            (Action::UiSounds, state(flag("sons_vidro", false))),
            (Action::TintIcons, state(flag("dock_icones_tingidos", false))),
            (Action::MusicPulse, state(flag("dock_pulso_musica", false))),
            (Action::MusicColors, state(flag("cores_musica", true))),
            (Action::QuickLook, state(flag("previa_rapida", true))),
            (Action::Explorer, state(flag("explorador", true))),
            (Action::ExplorerOpen, "Abrir"),
            (Action::Welcome, "Abrir"),
            (Action::Assistant, crate::assistant::Mode::from_setting(self.settings.get(crate::assistant::KEY)).label()),
            (Action::Tile, state(flag("janelas_teclado", true))),
            (Action::GameOverlay, state(flag("faixa_fps", false))),
            (Action::Browser, "Abrir"),
            (Action::Phone, state(self.phone.is_some())),
            (Action::PhonePair, "Mostrar"),
            (Action::PhoneKey, "Trocar"),
            (Action::Wallpaper, match self.settings.get("papel_de_parede") { Some("video") => "Vídeo", k => k.and_then(vitral_desktop::Scene::from_key).map_or("Do Windows", |s| s.info().1) }),
            (Action::WallpaperVideo, video_name.as_str()),
            (Action::Widgets, state(flag("widgets_mesa", false))),
            (Action::WidgetClock, state(witem(vitral_desktop::Item::Clock))),
            (Action::WidgetDate, state(witem(vitral_desktop::Item::Date))),
            (Action::WidgetWeather, state(witem(vitral_desktop::Item::Weather))),
            (Action::WidgetWorld, state(witem(vitral_desktop::Item::World))),
            (Action::WidgetCities, cities_label.as_str()),
            (Action::WidgetReminder, state(witem(vitral_desktop::Item::Reminder))),
            (Action::WidgetTasks, state(witem(vitral_desktop::Item::Tasks))),
            (Action::WidgetTimer, state(witem(vitral_desktop::Item::Timer))),
            (Action::WidgetBatteries, state(witem(vitral_desktop::Item::Batteries))),
            (Action::WidgetSystem, state(witem(vitral_desktop::Item::System))),
            (Action::WidgetMusic, state(witem(vitral_desktop::Item::Music))),
            (Action::WidgetPhoto, state(witem(vitral_desktop::Item::Photo))),
            (Action::WidgetPhotoFolder, photo_label.as_str()),
            (Action::WallpaperBattery, state(flag("parede_pausa_bateria", true))),
            (Action::GlassDock, state(flag("vidro_dock", true))),
            (Action::GlassBar, state(flag("vidro_barra", true))),
            (Action::GlassIsland, state(flag("vidro_ilha", true))),
            (Action::GlassPanels, state(flag("vidro_paineis", true))),
            (Action::GlassWidgets, state(flag("vidro_widgets", true))),
            (Action::PrintVisible, state(self.print_visible)),
            (Action::Notifications, state(self.toasts.is_some())),
            (Action::NotifyOnly, state(self.only_island)),
            (Action::Language, match self.settings.get("idioma") {
                None | Some("auto") => "Do Windows (automático)",
                v => v.and_then(vitral_core::i18n::Lang::from_code).unwrap_or(vitral_core::i18n::Lang::Pt).native_name(),
            }),
            (Action::Theme, theme_name.as_str()),
            (Action::Mode, match self.settings.get("modo") { Some("claro") => "Claro", Some("auto") => "Automático", Some("sol") => "Segue o sol", _ => "Escuro" }),
            (Action::NightLight, match self.settings.get("luz_noturna") { Some("sol") => "Do pôr ao nascer do sol", Some("sempre") => "Sempre", _ => "Desligada" }),
            (Action::NightStrength, match self.settings.get("luz_noturna_forca") { Some("suave") => "Suave", Some("forte") => "Forte", _ => "Média" }),
            (Action::SunWindows, state(flag("sol_tema_windows", false))),
            (Action::Accent, match self.settings.get("destaque") { Some("windows") => "Do Windows", Some("papel") => "Do papel de parede", _ => "Azul" }),
            (Action::Usage, usage.as_str()),
            (Action::UpdateCheck, "Abrir"),
            (Action::Export, "Exportar"),
            (Action::Import, "Importar"),
            (Action::RestoreSettings, "Restaurar"),
            (Action::DeskOrganize, "Organizar"),
            (Action::DeskDoubleClick, state(flag("icones_clique_duplo", false))),
            (Action::DeskMonitors, state(flag("icones_voltar_monitores", true))),
            (Action::DeskRules, state(flag("regras_novos_arquivos", false))),
            (Action::WinMonitors, state(flag("janelas_voltar_monitores", true))),
            (Action::DeskTemp, "Abrir".into()),
            (Action::DeskEditGroups, "Editar".into()),
            (Action::DeskVirtual, "Criar".into()),
            (Action::AgentBoard, "Ver sessões"),
            (Action::KeepAwake, state(flag("agentes_manter_acordado", true))),
            (Action::AiUsage, state(flag("uso_ias", true))),
            (Action::Flow, state(self.flow_on)),
            (Action::FlowNew, "Criar"),
            (Action::FlowRecipes, "Restaurar"),
            (Action::ClipAge, clip_age.as_str()),
            (Action::ClipIgnored, clip_ignored.as_str()),
            (Action::ClipImages, state(flag("historico_imagens", true))),
            (Action::TweakReset, "Voltar"),
            (Action::NetMonitor, state(flag("monitor_internet", false))),
            (Action::TextExpander, state(flag("expansor_texto", false))),
            (Action::TextExpanderEdit, "Abrir"),
            (Action::RestartPart, "Escolher"),
        ]
        .into_iter()
        .chain(BAR_ITEMS.iter().map(|(act, i)| (*act, state(!bar_hidden.contains(i)))))
        .chain(TWEAK_ROWS.iter().map(|(act, key, steps, labels, def)| (*act, tweak_label(&self.settings, key, steps, labels, *def)))).map(|(action, value)| (action, value.to_string())).collect();
        let (flow, flow_editor) = self.flow_rows();
        Snapshot {
            values,
            flow,
            flow_editor,
            scale: self.size_k,
            contrast: crate::appearance::high_contrast(),
            reduced: crate::appearance::reduced_motion(),
            notch: self.island.notch,
            undo: self.pref_undo.len(),
        }
    }

    // ---------- assistente ----------

    /// Liga o atalho do assistente e, no modo fixo, deixa a barra na área de trabalho.
    fn apply_assistant(&mut self) {
        use crate::assistant::Mode;
        let mode = if self.safe_mode { Mode::Off } else { Mode::from_setting(self.settings.get(crate::assistant::KEY)) };
        unsafe {
            use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
            use windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS;
            let _ = UnregisterHotKey(Some(self.hwnd), HK_ASSIST);
            crate::assistant::set_key(usize::MAX);
            if mode != Mode::Off {
                // O primeiro atalho livre (e que não seja o da busca).
                let got = crate::assistant::KEYS.iter().enumerate().filter(|(_, k)| k.2 != self.search_key).find(|(_, (m, vk, _))| {
                    RegisterHotKey(Some(self.hwnd), HK_ASSIST, HOT_KEY_MODIFIERS(*m) | MOD_NOREPEAT, *vk).is_ok()
                });
                match got {
                    Some((i, k)) => {
                        crate::assistant::set_key(i);
                        log::info!("assistente: atalho {}", k.2);
                    }
                    None => log::warn!("assistente: todos os atalhos já são de outros programas (use a bolinha da barra)"),
                }
            }
        }
        match mode {
            Mode::Off => self.close_assistant(),
            Mode::Shortcut => {
                if crate::assistant::is_pinned() {
                    self.close_assistant();
                }
            }
            Mode::Pinned => {
                if !crate::assistant::is_pinned() {
                    self.close_assistant();
                    self.open_assistant(true);
                }
            }
        }
    }

    fn open_assistant(&mut self, pinned: bool) {
        let Some(g) = &self.gfx else { return };
        let target = self.settings.get(crate::assistant::KEY_TARGET).and_then(|v| v.parse().ok()).unwrap_or(0);
        if let Err(e) = crate::assistant::open(&g.gpu, self.opts.prints, target, pinned) {
            log::warn!("assistente: não abriu ({e})");
        }
        self.sync_regions();
    }

    fn close_assistant(&mut self) {
        if crate::assistant::is_open() {
            crate::assistant::close();
            self.after_assistant_closed();
        }
    }

    fn after_assistant_closed(&mut self) {
        schedule_trim();
        if let Some(g) = &self.gfx {
            g.gpu.trim();
        }
        self.sync_regions();
    }

    /// Atalho ou botão da barra: abre/fecha; fixo, traz para a frente ou devolve ao fundo.
    fn toggle_assistant(&mut self) {
        use crate::assistant::Mode;
        let mode = Mode::from_setting(self.settings.get(crate::assistant::KEY));
        if mode == Mode::Off || self.safe_mode {
            return;
        }
        if crate::assistant::is_pinned() {
            crate::assistant::toggle_pinned();
        } else if crate::assistant::is_open() {
            self.close_assistant();
        } else {
            self.open_assistant(mode == Mode::Pinned);
            if mode == Mode::Pinned {
                crate::assistant::toggle_pinned();
            }
        }
    }

    fn on_assistant(&mut self, o: crate::assistant::Outcome) {
        use crate::assistant::Outcome;
        match o {
            Outcome::Closed => {
                self.after_assistant_closed();
                // Fixo e fechado sem querer (o Explorer reiniciou): volta daqui a pouco.
                if crate::assistant::Mode::from_setting(self.settings.get(crate::assistant::KEY)) == crate::assistant::Mode::Pinned {
                    unsafe {
                        let _ = SetTimer(Some(self.hwnd), TIMER_ASSIST_REOPEN, 1500, None);
                    }
                }
            }
            Outcome::Copied(name) => {
                let text = crate::text::trf("pergunta copiada: cole no {} com Ctrl+V", name);
                self.island.show_popup(Popup::Agent { name: "Assistente".into(), working: false, text }, Instant::now());
                self.dirty = true;
            }
            Outcome::Target(i) => {
                self.settings.set(crate::assistant::KEY_TARGET, &i.to_string());
                self.save_settings();
            }
        }
    }

    fn assist_frame(&mut self) {
        if let Some(g) = &self.gfx {
            crate::assistant::frame(&g.gpu, self.capture.as_ref(), self.quality);
        }
        if !crate::assistant::is_open() {
            self.after_assistant_closed();
        } else {
            self.sync_regions();
        }
    }

    fn open_preferences(&mut self) {
        let Some(g) = &self.gfx else { return };
        if let Err(error) = crate::preferences::open(&g.gpu, self.hwnd, self.opts.prints, self.preferences_snapshot()) {
            log::warn!("não deu para abrir as configurações: {error}");
        }
        self.sync_regions();
    }

    fn sync_preferences(&self) {
        if crate::preferences::is_open() {
            crate::preferences::sync(self.preferences_snapshot());
        }
    }

    /// Tema, idioma ou destaque mudou: tudo se redesenha.
    fn redraw_everything(&mut self) {
        // Troca animada entre claro e escuro: um quadro a cada ~16 ms até o fim.
        if crate::appearance::fading() {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_THEME_FADE, 16, None);
            }
        }
        self.redraw_glass();
        if self.desktop.is_some() {
            self.sync_desktop();
            if let Some(d) = &self.desktop {
                d.rebuild();
            }
        }
    }

    /// Pede um quadro novo do vidro de tudo (sem refazer os widgets da área de trabalho).
    fn redraw_glass(&mut self) {
        self.bg_dirty = true;
        self.dirty = true;
        for dock in self.dock.iter_mut().chain(&mut self.extra_docks) {
            dock.dirty = true;
        }
        if let Some(bar) = &mut self.topbar {
            bar.dirty = true;
            bar.mark_bg_dirty();
        }
        if let Some(launcher) = &mut self.launcher {
            launcher.dirty = true;
        }
        if let Some(switcher) = &mut self.switcher {
            switcher.dirty = true;
        }
    }

    /// Texto do monitor de consumo: o total medido pelo Windows e as partes que o Vitral sabe contar.
    fn usage_report(&self) -> String {
        use vitral_core::i18n::tr;
        let mb = |b: u64| b as f64 / 1048576.0;
        let mem = process_stats::memory();
        let cpu = self.usage_cpu.borrow_mut().sample();
        let heap = vitral_core::alloc::heap_current() as u64;
        let gpu = (self.gfx.as_ref().map(|g| g.gpu.mem.get()).unwrap_or(0) + self.capture.as_ref().map(|c| c.mirror_bytes()).unwrap_or(0)) as u64;
        let wall = vitral_desktop::screen_bytes() as u64;
        let state = |on: bool| tr(if on { "Ligado" } else { "Desligado" }).into_owned();
        let os = vitral_core::winver::get();
        let frame = self.first_frame_ms.map_or_else(|| tr("Indisponível").into_owned(), |ms| format!("{ms} ms"));
        let capture = self.capture.as_ref().map_or_else(|| tr("Vidro estático"), |c| c.kind().label().into());

        let mut out = format!(
            "VitralNT {} · {} ({})\n{}: {:.1} MB  ·  CPU {:.1}%\n\n",
            env!("CARGO_PKG_VERSION"), os.label(), os.build,
            tr("RAM privada"), mb(mem.private_working_set), cpu,
        );
        out.push_str(&format!("{}: {frame}\n", tr("Primeiro quadro")));
        out.push_str(&format!("{}: {capture}\n", tr("Captura do vidro")));
        out.push_str(&format!("{}: {}\n", tr("Monitores"), sys::monitors().len()));
        out.push_str(&format!("{}: {}\n\n", tr("Modo de segurança"), state(self.safe_mode)));
        out.push_str(&format!("{}\n", tr("Estimativas por componente")));
        out.push_str(&format!("{}: {:.1} MB\n", tr("Memória do código (heap)"), mb(heap)));
        out.push_str(&format!("{}: {:.1} MB\n", tr("Vidro Líquido (captura)"), mb(gpu)));
        out.push_str(&format!("{}: {}\n", tr("Papel de parede e widgets"), if self.desktop.is_some() { format!("{:.1} MB", mb(wall)) } else { tr("Desligado: 0 MB").into_owned() }));
        out.push_str(&format!("\n{}: {}\n", tr("Navegador rápido (WebView2)"), state(crate::browser::is_open())));
        out.push_str(&format!("{}: {}\n", tr("Celular"), state(self.phone.is_some())));
        out.push_str(&format!("{}: {}", tr("Notificações na ilha"), state(self.toasts.is_some())));

        // Histórico, aberturas e erros.
        out.push_str(&format!("\n\n{}\n", tr("Histórico (amostra a cada 5 min)")));
        for (label, n) in [(tr("Última hora"), 12usize), (tr("Últimas 24 horas"), 288)] {
            match self.health.summary(n) {
                Some(s) => out.push_str(&format!(
                    "{label} ({} {}): RAM {:.1} MB ({} {:.1}) · CPU {:.2}% ({} {:.1}%)\n",
                    s.n, tr("amostras"), s.ram_avg, tr("pico"), s.ram_max, s.cpu_avg, tr("pico"), s.cpu_max
                )),
                None => out.push_str(&format!("{label}: {}\n", tr("ainda sem amostras"))),
            }
        }
        if let Some((a, b)) = self.health.growing() {
            out.push_str(&format!("{}: {a:.1} → {b:.1} MB\n", tr("Atenção: a memória está subindo")));
        }
        let dir = vitral_core::paths::data_dir();
        let starts = crate::health::starts(&dir);
        if !starts.is_empty() {
            let last: Vec<String> = starts.iter().rev().take(5).map(|ms| format!("{ms} ms")).collect();
            out.push_str(&format!("{}: {}\n", tr("Aberturas (mais nova primeiro)"), last.join(" · ")));
        }
        let times = crate::health::timings();
        if !times.is_empty() {
            out.push_str(&format!("\n{}\n", tr("Tempo de desenho por parte (últimos 10–20 min)")));
            for (name, n, avg, max) in times {
                let flag = if crate::health::slow(avg, max) { format!("  ⚠ {}", tr("lenta")) } else { String::new() };
                out.push_str(&format!("{}: {avg:.1} ms {} · {} {max:.0} ms ({n} {}){flag}\n", tr(name), tr("em média"), tr("pior"), tr("quadros")));
            }
            out.push_str(&format!("{}\n\n", tr("Uma parte lenta pode ser reiniciada sozinha em Configurações › Geral › Reiniciar uma parte.")));
        }
        let (n, lines) = crate::health::errors(&dir.join("logs"), 3);
        out.push_str(&format!("{}: {n}\n", tr("Erros no registro")));
        for l in lines {
            out.push_str(&format!("  {l}\n"));
        }
        out
    }

    fn refresh_appearance(&mut self) {
        use crate::appearance;
        let before = (appearance::high_contrast(), appearance::reduced_motion());
        appearance::refresh(&self.settings);
        if before == (appearance::high_contrast(), appearance::reduced_motion()) {
            return;
        }
        self.update_capture();
        self.bg_dirty = true;
        self.dirty = true;
        for dock in self.dock.iter_mut().chain(&mut self.extra_docks) {
            dock.dirty = true;
        }
        if let Some(bar) = &mut self.topbar {
            bar.dirty = true;
            bar.mark_bg_dirty();
        }
        if let Some(launcher) = &mut self.launcher {
            launcher.dirty = true;
        }
        if let Some(switcher) = &mut self.switcher {
            switcher.dirty = true;
        }
    }

    /// Menu "qual parte reiniciar?" perto do mouse.
    fn ask_part_to_restart(&self) -> Option<u32> {
        use vitral_core::i18n::tr;
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            for (id, name) in [(1u32, "Dock"), (2, "Barra superior"), (3, "Vidro Líquido (captura)"), (4, "Busca"), (5, "Celular")] {
                let _ = AppendMenuW(menu, MF_STRING, id as usize, &HSTRING::from(tr(name).as_ref()));
            }
            let mut p = windows::Win32::Foundation::POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = SetForegroundWindow(self.hwnd);
            let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, p.x, p.y, Some(0), self.hwnd, None).0 as u32;
            let _ = DestroyMenu(menu);
            (id != 0).then_some(id)
        }
    }

    /// Fecha e abre de novo só uma parte, sem mexer no resto.
    fn restart_part(&mut self, which: u32) {
        use vitral_core::i18n::tr;
        let name = match which {
            1 if self.dock.is_some() => {
                self.stop_dock();
                self.start_dock();
                "Dock"
            }
            2 if self.topbar.is_some() => {
                self.stop_topbar();
                self.start_topbar();
                "Barra superior"
            }
            3 => {
                self.capture = None;
                self.update_capture();
                "Vidro Líquido (captura)"
            }
            4 => {
                if self.launcher_busy {
                    self.launcher_close_pending = true;
                } else {
                    self.launcher = None;
                }
                self.search = Some(crate::launcher::SearchData::load());
                "Busca"
            }
            5 if self.phone.is_some() => {
                self.stop_phone();
                self.start_phone();
                "Celular"
            }
            _ => {
                self.cmd_popup(tr("Essa parte está desligada").into_owned(), String::new());
                return;
            }
        };
        log::info!("reiniciada sozinha: {name}");
        self.cmd_popup(format!("{} {}", tr("Reiniciado:"), tr(name)), tr("O resto do VitralNT continuou aberto").into_owned());
        self.redraw_everything();
    }

    /// Grava o que ainda está só na memória (antes de copiar tudo).
    fn save_everything(&mut self) {
        let _ = self.settings.save();
        if let Some(p) = &mut self.prod {
            p.save_store();
        }
    }

    /// Cópia de tudo: confere, pergunta e abre o Vitral de novo com ela.
    fn import_everything(&mut self, dir: &std::path::Path, src: &std::path::Path) {
        let ask = "Trocar as configurações, o dock, os temas, as regras, as notas e as tarefas pelos desta cópia? O VitralNT fecha e abre de novo. O que você tem agora fica guardado na pasta antes-de-importar.\n\nUse só cópias suas: as regras podem abrir programas.";
        unsafe {
            if MessageBoxW(Some(self.hwnd), &crate::text::tw(ask), w!("VitralNT"), MB_YESNO | MB_ICONQUESTION) != IDYES {
                return;
            }
        }
        let Some(n) = crate::fullbackup::stage(dir, src) else {
            log::warn!("importação: arquivo inválido ou estragado");
            unsafe {
                let _ = MessageBoxW(Some(self.hwnd), &crate::text::tw("Este arquivo não é uma cópia do VitralNT ou está estragado. Nada mudou."), w!("VitralNT"), MB_OK | MB_ICONWARNING);
            }
            return;
        };
        log::info!("importação: {n} arquivo(s) prontos para a próxima abertura");
        self.save_everything();
        crate::stickies::close_all();
        watchdog::relaunch();
    }

    fn toggle_preference(&mut self, key: &str, default: bool) {
        self.settings.set_bool(key, !self.settings.get_bool(key, default));
    }

    fn apply_preference(&mut self, action: crate::preferences::Action) {
        use crate::preferences::Action::*;
        let command = match action {
            Autostart => Some(CMD_AUTOSTART),
            Shape => Some(if self.island.notch { CMD_SHAPE_ISLAND } else { CMD_SHAPE_NOTCH }),
            IslandPos => {
                let i = island::Pos::ALL.iter().position(|p| *p == self.island.pos).unwrap_or(0);
                Some(CMD_POS_BASE + (i + 1) % island::Pos::ALL.len())
            }
            Size => {
                let current = SIZES.iter().position(|item| (item.1 - self.size_k).abs() < 0.001).unwrap_or(1);
                Some(CMD_SIZE_BASE + (current + 1) % SIZES.len())
            }
            Quality => {
                use vitral_glass::Quality as Level;
                let current = [Level::Baixo, Level::Medio, Level::Alto, Level::Economia].iter().position(|q| *q == self.quality).unwrap_or(2);
                Some(CMD_Q_BASE + (current + 1) % 4)
            }
            IslandOpen => Some(if self.island.open_on_click_only { CMD_OPEN_HOVER } else { CMD_OPEN_CLICK }),
            Slim => Some(CMD_SLIM),
            Lyrics => Some(CMD_LYRICS),
            Dock => Some(CMD_DOCK),
            Bar => Some(CMD_BAR),
            _ => None,
        };
        if let Some(command) = command {
            self.on_command(command);
            return;
        }
        if matches!(action, Flow | FlowNew | FlowRecipes) {
            self.flow_action(action);
            return;
        }
        if self.extras_preference(action) {
            return;
        }
        match action {
            Contrast | Motion => {
                self.toggle_preference(if action == Contrast { "contraste_alto" } else { "movimento_reduzido" }, false);
                self.refresh_appearance();
            }
            Magnify | Mini | DockSize | DockHide | DockEdge | DockKeys => {
                match action {
                    DockKeys => self.toggle_preference("dock_alt_numeros", true),
                    Magnify => self.toggle_preference("dock_ampliacao", true),
                    Mini => self.toggle_preference("dock_mini_sempre", false),
                    DockSize => {
                        let sizes = dock::ICON_SIZES;
                        let current = sizes.iter().position(|item| Some(item.2) == self.settings.get("dock_tamanho")).unwrap_or(1);
                        self.settings.set("dock_tamanho", sizes[(current + 1) % sizes.len()].2);
                    }
                    DockHide => {
                        let next = match self.settings.get("dock_ocultar") { Some("nunca") => "inteligente", Some("sempre") => "nunca", _ => "sempre" };
                        self.settings.set("dock_ocultar", next);
                    }
                    DockEdge => {
                        // Embaixo → embaixo (barra) → esquerda → … → em cima (barra) → embaixo.
                        let e = dock::Edge::from_key(self.settings.get("dock_borda"));
                        let bar = self.settings.get("dock_estilo") == Some("barra");
                        let (e, bar) = if !bar {
                            (e, true)
                        } else {
                            let i = dock::Edge::ALL.iter().position(|x| *x == e).unwrap_or(0);
                            (dock::Edge::ALL[(i + 1) % 4], false)
                        };
                        self.settings.set("dock_borda", e.key());
                        self.settings.set("dock_estilo", if bar { "barra" } else { "dock" });
                    }
                    _ => unreachable!(),
                }
                for dock in self.dock.iter_mut().chain(&mut self.extra_docks) {
                    dock.apply_preferences(&self.settings);
                }
                self.apply_dock_keys();
            }
            IslandActivities => {
                self.toggle_preference("ilha_atividades", true);
                self.apply_island_activities();
            }
            IslandPriority => {
                let i = island::Priority::ALL.iter().position(|p| *p == self.island.priority).unwrap_or(0);
                let next = island::Priority::ALL[(i + 1) % island::Priority::ALL.len()];
                self.island.priority = next;
                self.settings.set("ilha_prioridade", next.key());
                self.dirty = true;
            }
            Google => {
                if crate::googlebar::installed() {
                    self.toggle_preference(crate::googlebar::KEY, crate::googlebar::DEFAULT);
                    self.sync_google();
                } else {
                    crate::googlebar::open_download();
                }
            }
            Taskbar => {
                if self.dock.is_some() && !self.safe_mode {
                    self.on_dock_request(dock::Request::ToggleTaskbar);
                }
            }
            Floating | Stats | AiUsage => {
                match action {
                    Floating => self.toggle_preference("barra_flutuante", true),
                    Stats => self.toggle_preference("barra_cpu_memoria", false),
                    AiUsage => self.toggle_preference("uso_ias", true),
                    _ => unreachable!(),
                }
                if let Some(bar) = &mut self.topbar {
                    bar.apply_preferences(&self.settings);
                }
            }
            BarMode | BarReset => {
                if action == BarMode {
                    let m = topbar::BarMode::from_setting(self.settings.get(topbar::BarMode::KEY)).next();
                    self.settings.set(topbar::BarMode::KEY, m.key());
                } else {
                    self.settings.set(topbar::Item::HIDDEN, "");
                    self.settings.set(topbar::Item::ORDER, "");
                }
                if let Some(bar) = &mut self.topbar {
                    bar.apply_preferences(&self.settings);
                }
            }
            a if BAR_ITEMS.iter().any(|(x, _)| *x == a) => {
                if let Some((_, item)) = BAR_ITEMS.iter().find(|(x, _)| *x == a) {
                    item.toggle(&mut self.settings);
                }
                if let Some(bar) = &mut self.topbar {
                    bar.apply_preferences(&self.settings);
                }
            }
            MicNotice => self.toggle_preference("aviso_microfone", true),
            Tray => {
                self.toggle_preference("barra_bandeja", true);
                if self.settings.get_bool("barra_bandeja", true) && self.topbar.is_some() {
                    self.start_tray();
                } else {
                    self.tray = None;
                }
                if let Some(bar) = &mut self.topbar { bar.dirty = true; }
            }
            SearchKey => {
                if self.search.is_some() {
                    let i = SEARCH_KEYS.iter().position(|(_, name)| *name == self.search_key).unwrap_or(0);
                    self.settings.set("atalho_busca", SEARCH_KEYS[(i + 1) % SEARCH_KEYS.len()].1);
                    self.register_search_key();
                }
            }
            AltTab | Tile => {
                self.toggle_preference(if action == AltTab { "alt_tab_vitral" } else { "janelas_teclado" }, true);
                self.apply_window_keys();
            }
            Converter => {
                self.toggle_preference("conversor", true);
                self.apply_converter();
            }
            ExplorerApps => {
                self.toggle_preference("menu_explorer_apps", true);
                self.apply_explorer_apps();
            }
            UiSounds => {
                self.toggle_preference("sons_vidro", false);
                let on = self.settings.get_bool("sons_vidro", false);
                crate::sounds::set_enabled(on);
                // Ligou: toca um, para a pessoa ouvir como é.
                crate::sounds::play(crate::sounds::Sound::Pin);
            }
            TintIcons | MusicPulse => {
                self.toggle_preference(if action == TintIcons { "dock_icones_tingidos" } else { "dock_pulso_musica" }, false);
                for dock in self.dock.iter_mut().chain(&mut self.extra_docks) {
                    dock.apply_preferences(&self.settings);
                }
                self.music_pulse_tick();
            }
            MusicColors => {
                self.toggle_preference("cores_musica", true);
                self.update_music_tint();
            }
            QuickLook => {
                self.toggle_preference("previa_rapida", true);
                self.apply_quicklook();
            }
            Explorer => {
                self.toggle_preference("explorador", true);
                self.apply_explorer();
            }
            ExplorerOpen => {
                self.open_explorer(None);
                return;
            }
            Welcome => {
                self.open_welcome();
                return;
            }
            Assistant => {
                let next = crate::assistant::Mode::from_setting(self.settings.get(crate::assistant::KEY)).next();
                self.settings.set(crate::assistant::KEY, next);
                self.save_settings();
                self.apply_assistant();
                if let Some(bar) = &mut self.topbar {
                    bar.apply_preferences(&self.settings);
                }
                self.sync_preferences();
                return;
            }
            GameOverlay => {
                self.toggle_preference("faixa_fps", false);
                self.update_game_overlay();
            }
            Browser => {
                self.toggle_browser();
                return;
            }
            Phone => {
                let on = self.phone.is_none();
                self.set_phone(on);
                return;
            }
            PhonePair => {
                crate::preferences::close();
                self.pair_phone();
                return;
            }
            PhoneKey => {
                self.new_phone_key();
                return;
            }
            Wallpaper => {
                self.pick_wallpaper();
                return;
            }
            WallpaperVideo => {
                if let Some(p) = crate::sys::choose_video(self.hwnd) {
                    self.settings.set("papel_video", &p);
                    self.settings.set("papel_de_parede", "video");
                    self.save_settings();
                    self.sync_desktop();
                }
                self.sync_preferences();
                return;
            }
            Language => {
                // Lista no mouse: "do Windows" (o padrão) ou um dos idiomas, cada um no próprio nome.
                use vitral_core::i18n::Lang;
                let chosen = self.settings.get("idioma").filter(|v| *v != "auto").and_then(Lang::from_code);
                let pick = unsafe {
                    let Ok(menu) = CreatePopupMenu() else { return };
                    let flag = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
                    let _ = AppendMenuW(menu, flag(chosen.is_none()), 1, &crate::text::tw("Do Windows (automático)"));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    for (i, l) in Lang::ALL.iter().enumerate() {
                        let name: Vec<u16> = l.native_name().encode_utf16().chain(Some(0)).collect();
                        let _ = AppendMenuW(menu, flag(chosen == Some(*l)), 2 + i, PCWSTR(name.as_ptr()));
                    }
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let owner = crate::preferences::hwnd().unwrap_or(self.hwnd);
                    let _ = SetForegroundWindow(owner);
                    let cmd = crate::menu::track(menu, TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN, p.x, p.y, owner);
                    let _ = DestroyMenu(menu);
                    cmd
                };
                let next = match pick {
                    0 => return,
                    1 => None,
                    n => Lang::ALL.get(n - 2).copied(),
                };
                self.settings.set("idioma", next.map_or("auto", |l| l.code()));
                self.save_settings();
                vitral_core::i18n::apply_setting(self.settings.get("idioma"));
                self.redraw_everything();
                crate::explorer::relabel();
                crate::preferences::relabel();
                self.sync_preferences();
                return;
            }
            NightLight | NightStrength | SunWindows => {
                match action {
                    NightLight => {
                        let next = match self.settings.get("luz_noturna") { Some("sol") => "sempre", Some("sempre") => "desligada", _ => "sol" };
                        self.settings.set("luz_noturna", next);
                    }
                    NightStrength => {
                        let next = match self.settings.get("luz_noturna_forca") { Some("suave") => "media", Some("forte") => "suave", _ => "forte" };
                        self.settings.set("luz_noturna_forca", next);
                        // Mesma força, outra cor: aplica já.
                        self.night.reapply(&self.settings);
                    }
                    _ => {
                        let on = !self.settings.get_bool("sol_tema_windows", false);
                        self.settings.set("sol_tema_windows", if on { "true" } else { "false" });
                        if on && self.settings.get("modo") == Some("sol") {
                            let day = crate::sunlight::is_day(&self.settings);
                            std::thread::spawn(move || crate::sunlight::set_windows_light(day));
                        }
                    }
                }
                self.save_settings();
                self.sun_tick();
                self.sync_preferences();
                return;
            }
            Theme | Mode | Accent => {
                match action {
                    Theme => {
                        // Temas do Vitral e depois os instalados na pasta de temas.
                        let mut all: Vec<String> = crate::appearance::Theme::ALL.iter().map(|t| t.key().to_string()).collect();
                        all.extend(crate::appearance::PRESETS.iter().map(|p| format!("pronto:{}", p.0)));
                        all.extend(crate::appearance::installed_themes().into_iter().map(|n| format!("pacote:{n}")));
                        let cur = self.settings.get("tema").unwrap_or("vidro_liquido").to_string();
                        let i = all.iter().position(|t| *t == cur).unwrap_or(0);
                        self.settings.set("tema", &all[(i + 1) % all.len()]);
                    }
                    Mode => {
                        let next = match self.settings.get("modo") { Some("claro") => "auto", Some("auto") => "sol", Some("sol") => "escuro", _ => "claro" };
                        self.settings.set("modo", next);
                        if next == "sol" && self.settings.get_bool("sol_tema_windows", false) {
                            let day = crate::sunlight::is_day(&self.settings);
                            std::thread::spawn(move || crate::sunlight::set_windows_light(day));
                        }
                    }
                    _ => {
                        let next = match self.settings.get("destaque") { Some("windows") => "papel", Some("papel") => "azul", _ => "windows" };
                        self.settings.set("destaque", next);
                    }
                }
                self.save_settings();
                crate::appearance::refresh_look(&self.settings);
                self.redraw_everything();
                self.sync_preferences();
                return;
            }
            Usage => {
                let text = self.usage_report();
                unsafe {
                    let _ = MessageBoxW(Some(self.hwnd), &HSTRING::from(text), &crate::text::tw("Consumo"), MB_OK | MB_ICONINFORMATION);
                }
                self.sync_preferences();
                return;
            }
            Export => {
                self.save_everything();
                if let Some(dest) = crate::sys::choose_settings_file(self.hwnd, true) {
                    use vitral_core::i18n::tr;
                    let (text, icon) = match crate::fullbackup::export(&vitral_core::paths::data_dir(), std::path::Path::new(&dest)) {
                        Ok((n, skipped)) => {
                            log::info!("cópia de tudo gravada: {n} arquivo(s), {skipped} grande(s) demais de fora");
                            let mut t = tr("Cópia pronta: configurações, dock, temas, ícones, regras, notas, tarefas e cópias fixadas. Guarde num lugar seguro, porque ela tem os seus textos. A chave do celular fica de fora.").into_owned();
                            if skipped > 0 {
                                t.push_str(&format!("\n\n{}: {skipped}", tr("Arquivos grandes demais que ficaram de fora")));
                            }
                            (t, MB_ICONINFORMATION)
                        }
                        Err(e) => {
                            log::warn!("não deu para exportar: {e}");
                            (format!("{}\n\n{e}", tr("Não deu para gravar a cópia.")), MB_ICONWARNING)
                        }
                    };
                    unsafe {
                        let _ = MessageBoxW(Some(self.hwnd), &HSTRING::from(text), w!("VitralNT"), MB_OK | icon);
                    }
                }
                return;
            }
            RestoreSettings => {
                use vitral_core::i18n::tr;
                let dir = vitral_core::paths::data_dir();
                let _ = self.settings.save();
                let msg = match crate::health::restore_previous(&dir) {
                    Some(date) => {
                        self.settings = Settings::load();
                        vitral_core::i18n::apply_setting(self.settings.get("idioma"));
                        crate::appearance::refresh(&self.settings);
                        crate::appearance::refresh_look(&self.settings);
                        self.sync_desktop();
                        self.sync_toasts();
                        self.redraw_everything();
                        log::info!("configurações restauradas da cópia de {date}");
                        format!("{} {date}. {}", tr("Configurações restauradas da cópia de"), tr("As de agora ficaram em config.antes-de-restaurar.ini. Algumas mudanças aparecem quando o VitralNT abrir de novo."))
                    }
                    None => tr("Não há uma cópia diferente das configurações de agora. O VitralNT guarda uma por dia (as 7 últimas).").into_owned(),
                };
                unsafe {
                    let _ = MessageBoxW(Some(self.hwnd), &HSTRING::from(msg), w!("VitralNT"), MB_OK | MB_ICONINFORMATION);
                }
                self.sync_preferences();
                return;
            }
            Import => {
                if let Some(src) = crate::sys::choose_settings_file(self.hwnd, false) {
                    let dir = vitral_core::paths::data_dir();
                    if !src.to_lowercase().ends_with(".ini") {
                        self.import_everything(&dir, std::path::Path::new(&src));
                        return;
                    }
                    let cfg = dir.join("config.ini");
                    // Guarda as atuais antes de trocar.
                    let _ = self.settings.save();
                    let _ = std::fs::copy(&cfg, dir.join("config.antes-de-importar.ini"));
                    match std::fs::read_to_string(&src) {
                        Ok(text) if text.contains('=') => {
                            vitral_core::settings::flush();
                            if vitral_core::safefile::write(&cfg, text).is_ok() {
                                self.settings = Settings::load();
                                vitral_core::i18n::apply_setting(self.settings.get("idioma"));
                                crate::appearance::refresh(&self.settings);
                                crate::appearance::refresh_look(&self.settings);
                                self.sync_desktop();
                                self.sync_toasts();
                                self.redraw_everything();
                                self.sync_preferences();
                                log::info!("configurações importadas de {src}");
                                unsafe {
                                    let _ = MessageBoxW(
                                        Some(self.hwnd),
                                        &crate::text::tw("Configurações importadas. Algumas mudanças aparecem quando o VitralNT abrir de novo."),
                                        w!("VitralNT"),
                                        MB_OK | MB_ICONINFORMATION,
                                    );
                                }
                            }
                        }
                        _ => log::warn!("arquivo de configurações inválido: {src}"),
                    }
                }
                return;
            }
            Notifications => {
                let on = self.toasts.is_none();
                self.settings.set_bool("notificacoes_ilha", on);
                self.save_settings();
                self.sync_toasts();
                self.sync_preferences();
                return;
            }
            NotifyOnly => {
                self.toggle_preference("notificacoes_so_ilha", true);
                self.save_settings();
                self.sync_toasts();
                self.sync_preferences();
                return;
            }
            GlassDock | GlassBar | GlassIsland | GlassPanels | GlassWidgets => {
                use crate::appearance::Surface;
                let surface = match action {
                    GlassDock => Surface::Dock,
                    GlassBar => Surface::Bar,
                    GlassIsland => Surface::Island,
                    GlassPanels => Surface::Panels,
                    _ => Surface::Widgets,
                };
                self.toggle_preference(surface.key(), true);
                self.save_settings();
                crate::appearance::refresh_look(&self.settings);
                log::info!("vidro ao vivo em {}: {}", surface.key(), crate::appearance::live_glass(surface));
                self.update_capture();
                self.bg_dirty = true;
                self.dirty = true;
                for dock in self.dock.iter_mut().chain(&mut self.extra_docks) {
                    dock.dirty = true;
                    dock.bg_dirty = true;
                }
                if let Some(bar) = &mut self.topbar {
                    bar.dirty = true;
                    bar.mark_bg_dirty();
                }
                if surface == Surface::Widgets {
                    self.sync_desktop();
                }
                self.sync_preferences();
                return;
            }
            PrintVisible => {
                self.on_command(CMD_PRINT);
                self.sync_preferences();
                return;
            }
            WallpaperBattery => {
                self.toggle_preference("parede_pausa_bateria", true);
                self.save_settings();
                self.sync_desktop();
                self.sync_preferences();
                return;
            }
            Widgets => {
                self.toggle_preference("widgets_mesa", false);
                self.save_settings();
                self.sync_desktop();
                self.sync_preferences();
                return;
            }
            WidgetClock | WidgetDate | WidgetWeather | WidgetWorld | WidgetReminder | WidgetTasks | WidgetTimer | WidgetBatteries | WidgetSystem
            | WidgetMusic | WidgetPhoto => {
                use vitral_desktop::Item;
                let item = match action {
                    WidgetClock => Item::Clock,
                    WidgetDate => Item::Date,
                    WidgetWeather => Item::Weather,
                    WidgetWorld => Item::World,
                    WidgetReminder => Item::Reminder,
                    WidgetTasks => Item::Tasks,
                    WidgetTimer => Item::Timer,
                    WidgetBatteries => Item::Batteries,
                    WidgetSystem => Item::System,
                    WidgetMusic => Item::Music,
                    _ => Item::Photo,
                };
                let (key, default) = item.setting();
                self.toggle_preference(key, default);
                // Escolher um widget já liga os widgets (senão a escolha não apareceria).
                if self.settings.get_bool(key, default) {
                    self.settings.set_bool("widgets_mesa", true);
                }
                self.save_settings();
                self.sync_desktop();
                self.sync_desktop_info();
                self.sync_preferences();
                return;
            }
            WidgetCities => {
                // Lista no mouse: marcar ou desmarcar uma cidade (até 4).
                let chosen = self.widget_cities();
                let pick = unsafe {
                    let Ok(menu) = CreatePopupMenu() else { return };
                    for (i, (city, _)) in crate::command::CITIES.iter().enumerate() {
                        let on = chosen.iter().any(|c| c == city);
                        let flags = if on { MF_STRING | MF_CHECKED } else if chosen.len() >= 4 { MF_STRING | MF_GRAYED } else { MF_STRING };
                        let _ = AppendMenuW(menu, flags, 1 + i, &crate::text::tw(city));
                    }
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let owner = crate::preferences::hwnd().unwrap_or(self.hwnd);
                    let _ = SetForegroundWindow(owner);
                    let cmd = crate::menu::track(menu, TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN, p.x, p.y, owner);
                    let _ = DestroyMenu(menu);
                    cmd
                };
                if let Some((city, _)) = pick.checked_sub(1).and_then(|i| crate::command::CITIES.get(i)) {
                    let mut list = chosen;
                    match list.iter().position(|c| c == city) {
                        Some(i) => {
                            list.remove(i);
                        }
                        None if list.len() < 4 => list.push(city.to_string()),
                        None => {}
                    }
                    self.settings.set("widget_cidades", &list.join(","));
                    self.settings.set_bool(vitral_desktop::Item::World.setting().0, !list.is_empty());
                    self.save_settings();
                    self.sync_desktop();
                }
                self.sync_preferences();
                return;
            }
            WidgetPhotoFolder => {
                let owner = crate::preferences::hwnd().unwrap_or(self.hwnd);
                if let Some(p) = crate::sys::choose_folder(owner, "Escolha a pasta das fotos") {
                    self.settings.set("widget_fotos", &p);
                    self.settings.set_bool(vitral_desktop::Item::Photo.setting().0, true);
                    self.settings.set_bool("widgets_mesa", true);
                    self.save_settings();
                    self.sync_desktop();
                }
                self.sync_preferences();
                return;
            }
            AgentBoard => {
                crate::preferences::close();
                self.user_hidden = false;
                self.island.agents_panel = true;
                self.island.agents_page = 0;
                self.set_visible_state();
                return;
            }
            KeepAwake => {
                self.toggle_preference("agentes_manter_acordado", true);
                self.agents_changed();
            }
            ClipAge => {
                let opts = [0u64, 1, 24, 24 * 7];
                let cur = self.settings.get("historico_apagar_horas").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                let i = opts.iter().position(|o| *o == cur).unwrap_or(0);
                let next = opts[(i + 1) % opts.len()];
                self.settings.set("historico_apagar_horas", &next.to_string());
            }
            ClipIgnored => self.settings.set("historico_ignorar", ""),
            DeskOrganize => {
                self.run_command(crate::command::Cmd::DeskOrganize, HWND::default());
                return;
            }
            DeskDoubleClick => {
                self.toggle_preference("icones_clique_duplo", false);
                self.apply_window_keys();
            }
            DeskMonitors => self.toggle_preference("icones_voltar_monitores", true),
            WinMonitors => self.toggle_preference("janelas_voltar_monitores", true),
            DeskRules => {
                self.desk_rules_toggle();
                return;
            }
            DeskTemp => {
                self.desk_temp();
                return;
            }
            DeskEditGroups => {
                if !crate::deskgroups::edit_groups() {
                    use vitral_core::i18n::tr;
                    self.cmd_popup(tr("Ainda não há grupos").into_owned(), tr("Organize antes: \"organizar área de trabalho\" na busca").into_owned());
                }
                return;
            }
            DeskVirtual => {
                use vitral_core::i18n::tr;
                crate::vgroups::create(&tr("Grupo"));
                self.cmd_popup(tr("Grupo virtual criado").into_owned(), tr("Arraste arquivos, pastas ou programas para dentro").into_owned());
                return;
            }
            RestartPart => {
                if let Some(which) = self.ask_part_to_restart() {
                    self.restart_part(which);
                }
            }
            TextExpander => {
                self.toggle_preference("expansor_texto", false);
                self.apply_window_keys();
            }
            TextExpanderEdit => {
                crate::expander::load();
                crate::apps::launch(&format!("notepad.exe \"{}\"", crate::expander::file().display()));
            }
            NetMonitor => {
                self.toggle_preference("monitor_internet", false);
                self.apply_window_keys();
            }
            UpdateCheck => {
                crate::apps::launch(crate::updates::PAGE);
            }
            TweakReset => {
                for (_, key, _, _, def) in TWEAK_ROWS {
                    self.settings.set(key, &def.to_string());
                }
                self.save_settings();
                crate::appearance::refresh_look(&self.settings);
                self.redraw_everything();
            }
            TweakRefraction | TweakOpacity | TweakEdge | TweakShine | TweakGrain | TweakShadow | TweakCorners | AnimSpeed | AnimBounce => {
                if let Some((_, key, steps, _, def)) = TWEAK_ROWS.iter().find(|r| r.0 == action) {
                    let next = (tweak_index(&self.settings, key, steps, *def) + 1) % steps.len();
                    self.settings.set(key, &steps[next].to_string());
                    self.save_settings();
                    crate::appearance::refresh_look(&self.settings);
                    self.redraw_everything();
                }
            }
            ClipImages => self.toggle_preference("historico_imagens", true),
            _ => return,
        }
        self.save_settings();
        self.sync_preferences();
    }

    fn save_settings(&self) {
        self.settings.save_later();
    }

    /// O pontinho da engrenagem e o "Baixar a versão X" do menu ficam até a pessoa atualizar.
    fn sync_new_version(&mut self) {
        let v = self.settings.get("versao_nova").filter(|v| crate::updates::ENABLED && self.settings.get_bool("avisar_versao", true) && crate::updates::newer(v)).map(str::to_string);
        if let Some(b) = &mut self.topbar
            && b.new_version != v
        {
            b.new_version = v;
            b.dirty = true;
        }
    }

    /// Pergunta se há versão nova: uma vez por dia, só com a opção ligada (ou já, se `asked`).
    fn check_version(&mut self, asked: bool) {
        if !crate::updates::ENABLED || !self.settings.get_bool("avisar_versao", true) || self.opts.demo.is_some() || self.opts.quit_after.is_some() {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        if asked || crate::updates::due(self.settings.get("versao_conferida"), now) {
            self.settings.set("versao_conferida", &now.to_string());
            self.save_settings();
            crate::updates::check(self.hwnd, asked);
        }
    }

    fn on_version_answer(&mut self, asked: bool) {
        use crate::updates::Answer;
        use vitral_core::i18n::tr;
        match crate::updates::take() {
            Some(Answer::New(v)) => {
                self.settings.set("versao_nova", &v);
                self.sync_new_version();
                // Cada versão é avisada uma vez só.
                if asked || self.settings.get("versao_avisada") != Some(v.as_str()) {
                    self.settings.set("versao_avisada", &v);
                    self.save_settings();
                    self.flow_popup(crate::text::trf("Nova versão {}", &v), tr("Clique para abrir a página de download.").into_owned(), Some(crate::updates::PAGE.into()));
                }
            }
            Some(a) if asked => {
                let text = match a {
                    Answer::NotPublic => "O VitralNT ainda não tem versões públicas para comparar.",
                    Answer::Failed => "Sem resposta agora. O VitralNT tenta de novo amanhã.",
                    _ => "Você já está na versão mais nova.",
                };
                self.cmd_popup(tr("Avisar quando sair versão nova").into_owned(), tr(text).into_owned());
            }
            _ => {}
        }
    }

    /// Escala nova (DPI ou tamanho mudou): fontes, janela e região.
    fn apply_scale(&mut self) {
        self.scale = self.dpi * self.size_k;
        if let Some(g) = &mut self.gfx {
            if let Ok(f) = Fonts::new(&g.gpu.dwrite, self.scale) {
                g.fonts = f;
            }
        }
        self.region = None;
        self.reposition();
        self.dirty = true;
    }

    /// Carregador ligado/desligado e bateria fraca.
    fn on_power_change(&mut self) {
        let Some((ac, pct)) = power_status() else {
            // A bateria saiu (ou o Windows não sabe mais dela): melhor sem número do que com um velho.
            if self.power.take().is_some()
                && let Some(b) = &mut self.topbar
            {
                b.battery = None;
                b.dirty = true;
            }
            return;
        };
        let now = Instant::now();
        let old = self.power.replace((ac, pct));
        if let Some(b) = &mut self.topbar {
            if b.battery != self.power {
                b.battery = self.power;
                b.dirty = true;
            }
        }
        if ac {
            self.low_warned = 100;
        }
        self.flow_battery();
        match old {
            Some((was_ac, _)) if was_ac != ac => {
                log::info!("energia: {} ({pct}%)", if ac { "carregador ligado" } else { "na bateria" });
                self.island.show_popup(Popup::Battery { percent: pct, charging: ac, low: false }, now);
            }
            _ if !ac && pct <= 20 && pct < self.low_warned && (pct <= 10 || self.low_warned > 20) => {
                self.low_warned = if pct <= 10 { 10 } else { 20 };
                log::info!("bateria fraca: {pct}%");
                self.island.show_popup(Popup::Battery { percent: pct, charging: false, low: true }, now);
            }
            _ => return,
        }
        self.raise();
        self.dirty = true;
    }

    fn toggle_hidden(&mut self) {
        self.user_hidden = !self.user_hidden;
        log::info!("ilha {}", if self.user_hidden { "escondida" } else { "visível" });
        self.settings.set_bool("ilha_escondida", self.user_hidden);
        self.save_settings();
        if !self.user_hidden {
            crate::dockcard::close();
        }
        self.set_visible_state();
        self.sync_preferences();
    }

    fn finish(&mut self) -> i32 {
        self.night.off();
        crate::keyhook::stop();
        crate::preferences::close();
        crate::convwheel::close();
        crate::assistant::close();
        crate::browser::close();
        // Nenhuma janela pode sobrar para depois do fim do programa.
        crate::explorer::close();
        self.close_gpu_windows();
        self.game_overlay.shutdown();
        crate::phone::window::close();
        self.phone = None;
        self.desktop = None;
        self.toasts = None;
        vitral_core::settings::flush();
        let mem = process_stats::memory();
        let cap = self.capture.as_ref().map(|c| c.stats()).unwrap_or_default();
        log::info!(
            "RESUMO: RAM privada {:.1} MB, heap Rust {:.0} KB (pico {:.0} KB), GPU nossa {:.1} MB, quadros {}, fundos {}, captura {} ({} relevantes, {} nossos ignorados), {:.0} s",
            mem.private_working_set as f64 / 1048576.0,
            vitral_core::alloc::heap_current() as f64 / 1024.0,
            vitral_core::alloc::heap_peak() as f64 / 1024.0,
            (self.gfx.as_ref().map(|g| g.gpu.mem.get()).unwrap_or(0)
                + self.capture.as_ref().map(|c| c.mirror_bytes()).unwrap_or(0)) as f64
                / 1048576.0,
            self.frames,
            self.bg_updates,
            cap.frames,
            cap.relevant,
            cap.self_skipped,
            self.start.elapsed().as_secs_f64(),
        );
        log::info!(
            "quadros: dock {}, barra superior {}",
            self.dock.as_ref().map_or(0, |d| d.frames),
            self.topbar.as_ref().map_or(0, |b| b.frames)
        );
        if let Some(mut d) = self.dock.take() {
            d.destroy();
        }
        for mut d in self.extra_docks.drain(..) {
            d.destroy();
        }
        if let Some(mut b) = self.topbar.take() {
            b.destroy();
        }
        // A bandeja sai antes: os programas voltam a falar só com o Explorer.
        self.tray = None;
        self.net = None;
        if let Some(mut p) = self.prod.take() {
            p.save_store();
        }
        if self.taskbar_hidden {
            self.unhook_tray();
            vitral_shell::taskbar::restore();
            log::info!("barra de tarefas devolvida ao sair");
        }
        if self.only_island {
            crate::toasts::put_back();
            crate::sys::windows_volume_osd(true);
        }
        if !self.opts.demo.is_some() && self.opts.quit_after.is_none() {
            started_ok();
        }
        self.media = None;
        self.volume = None;
        self.privacy = None;
        self.capture = None;
        self.gfx = None;
        0
    }
}

/// Guarda o arranjo dos ícones da área de trabalho. Quem responde é o Explorer, que pode estar
/// ocupado: fora da thread da tela, e só uma leitura por vez.
fn save_desktop_layout() {
    static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            crate::deskicons::save_layout();
            if com {
                CoUninitialize();
            }
        }
        BUSY.store(false, Ordering::Release);
    });
}

/// Nome da unidade ("PENDRIVE"), ou vazio.
fn drive_label(letter: char) -> String {
    let root = HSTRING::from(format!("{letter}:\\"));
    let mut name = [0u16; 64];
    unsafe {
        if windows::Win32::Storage::FileSystem::GetVolumeInformationW(&root, Some(&mut name), None, None, None, None).is_err() {
            return String::new();
        }
    }
    let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..n]).trim().to_string()
}

/// Pendrive, cartão ou disco USB (não conta CD nem unidades de rede).
fn drive_is_external(letter: char) -> bool {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    let t = unsafe { GetDriveTypeW(&HSTRING::from(format!("{letter}:\\"))) };
    t == DRIVE_REMOVABLE || t == DRIVE_FIXED
}

fn power_status() -> Option<(bool, u8)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s).ok()? };
    if s.BatteryFlag & 128 != 0 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some((s.ACLineStatus == 1, s.BatteryLifePercent))
}

unsafe fn create_bitmap(gpu: &Gpu, a: &Artwork) -> windows_core::Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    unsafe {
        gpu.d2d.CreateBitmap(
            D2D_SIZE_U { width: a.width, height: a.height },
            Some(a.bgra.as_ptr() as *const _),
            a.width * 4,
            &props,
        )
    }
}

/// Lado do "ambiente" da capa: tão pequeno que, esticado com suavização, vira um degradê das cores dela.
const AMBIENT_PX: u32 = 12;

/// Reduz a capa a 12×12 (média de cada bloco) para o fundo imersivo da ilha.
/// Lê os atalhos de links guardados (um por linha).
fn load_links() -> Vec<String> {
    std::fs::read_to_string(vitral_core::paths::data_dir().join("links.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("http://") || l.starts_with("https://"))
        .map(String::from)
        .collect()
}

fn save_links(links: &[String]) {
    let path = vitral_core::paths::data_dir().join("links.txt");
    if let Err(e) = vitral_core::safefile::write(&path, links.join("\n")) {
        log::warn!("links: não deu para salvar: {e}");
    }
}

/// Nome bonito de um link: (título, detalhe, ícone). Sem internet: só olha o endereço.
fn link_label(url: &str) -> (String, String, &'static str) {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.trim_start_matches("www.").trim_start_matches("m.").to_lowercase();
    let path = path.split(['?', '#']).next().unwrap_or("");
    let seg: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let decode = |s: &str| {
        let mut out = Vec::new();
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(if b[i] == b'+' { b' ' } else { b[i] });
            i += 1;
        }
        String::from_utf8_lossy(&out).replace(['-', '_'], " ")
    };
    let kind = |k: &str| vitral_core::i18n::tr(k).into_owned();
    let music = "\u{E8D6}";
    let video = "\u{E714}";
    let doc = "\u{E8A5}";
    let web = "\u{E774}";
    let (what, g) = if host.contains("spotify.com") {
        (match seg.first().copied() { Some("playlist") => kind("Playlist no Spotify"), Some("album") => kind("Álbum no Spotify"), Some("artist") => kind("Artista no Spotify"), Some("track") => kind("Música no Spotify"), Some("episode" | "show") => kind("Podcast no Spotify"), _ => "Spotify".into() }, music)
    } else if host.contains("deezer.com") {
        (if path.contains("playlist") { kind("Playlist no Deezer") } else { "Deezer".into() }, music)
    } else if host.contains("music.youtube.com") {
        (if path.contains("playlist") { kind("Playlist no YouTube Music") } else { "YouTube Music".into() }, music)
    } else if host.contains("youtube.com") || host == "youtu.be" {
        (if url.contains("list=") { kind("Playlist no YouTube") } else { kind("Vídeo no YouTube") }, video)
    } else if host.contains("docs.google.com") {
        (kind("Documento do Google"), doc)
    } else if host.contains("medium.com") || host.contains("substack.com") || host.contains("notion.") || host.contains("wikipedia.org") {
        (kind("Texto"), doc)
    } else {
        (host.clone(), web)
    };
    // Título: o último pedaço do caminho que pareça um nome (não um código).
    let title = seg
        .iter()
        .rev()
        .map(|s| decode(s))
        .find(|s| s.chars().filter(|c| c.is_alphabetic()).count() >= 4 && s.contains(' '))
        .map(|s| s.trim_end_matches(".html").trim().to_string());
    match title {
        Some(t) => (t.chars().take(70).collect(), format!("{what} · {host}"), g),
        None if what == host => (host, url.chars().take(80).collect(), g),
        None => (what, host, g),
    }
}

unsafe fn create_ambient(gpu: &Gpu, a: &Artwork) -> windows_core::Result<ID2D1Bitmap1> {
    let n = AMBIENT_PX;
    let (w, h) = (a.width.max(1), a.height.max(1));
    let mut px = vec![0u8; (n * n * 4) as usize];
    for by in 0..n {
        for bx in 0..n {
            let (x0, x1) = (bx * w / n, ((bx + 1) * w / n).max(bx * w / n + 1).min(w));
            let (y0, y1) = (by * h / n, ((by + 1) * h / n).max(by * h / n + 1).min(h));
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            // Pula pixels para não percorrer capas grandes inteiras (o resultado é o mesmo).
            let step = ((x1 - x0) / 8).max(1);
            for y in (y0..y1).step_by(step as usize) {
                for x in (x0..x1).step_by(step as usize) {
                    let i = ((y * w + x) * 4) as usize;
                    if let Some(p) = a.bgra.get(i..i + 4) {
                        for k in 0..4 {
                            sum[k] += p[k] as u64;
                        }
                        count += 1;
                    }
                }
            }
            let o = ((by * n + bx) * 4) as usize;
            for k in 0..4 {
                px[o + k] = (sum[k] / count.max(1)) as u8;
            }
        }
    }
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    unsafe { gpu.d2d.CreateBitmap(D2D_SIZE_U { width: n, height: n }, Some(px.as_ptr() as *const _), n * 4, &props) }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(a) = app() {
        a.check_fullscreen();
        a.flow_windows_moved(Instant::now());
        crate::reading::follow(unsafe { GetForegroundWindow() });
        watchdog::busy(watchdog::Ui::Foreground);
        a.raise();
        for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
            d.check_overlap();
        }
        if let Some(b) = &mut a.topbar {
            b.on_foreground();
        }
        a.desk_popup();
    }
}

/// Uma janela apareceu (só ligado quando há regras de janela).
unsafe extern "system" fn on_any_show(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW.0 || id_child != 0 {
        return;
    }
    // Só janelas de primeiro nível; o resto (menus, dicas) é descartado aqui, sem custo.
    if unsafe { GetAncestor(hwnd, GA_ROOT) } != hwnd {
        return;
    }
    if let Some(a) = app() {
        if a.rule_pending.len() < 64 {
            a.rule_pending.push(hwnd.0 as isize);
            unsafe {
                let _ = SetTimer(Some(a.hwnd), TIMER_RULES, 250, None);
            }
        }
    }
}

/// O Explorer mostrou uma janela: se for a barra e ela deve ficar escondida, esconde.
unsafe extern "system" fn on_explorer_show(_: HWINEVENTHOOK, _: u32, hwnd: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW.0 || !app().is_some_and(|a| a.taskbar_hidden) {
        return;
    }
    unsafe {
        let mut buf = [0u16; 32];
        let n = GetClassNameW(hwnd, &mut buf).max(0) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        if class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd" {
            let _ = ShowWindowAsync(hwnd, SW_HIDE);
        }
    }
}

/// Janela escondida/mostrada pelo Windows (apps da loja, outras áreas de trabalho).
unsafe extern "system" fn on_cloak(_: HWINEVENTHOOK, _: u32, _: HWND, id_object: i32, _: i32, _: u32, _: u32) {
    if id_object != OBJID_WINDOW.0 {
        return;
    }
    if let Some(a) = app() {
        for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
            d.on_cloak_change();
        }
    }
}

/// Uma janela terminou de mudar de lugar ou voltou do minimizado.
unsafe extern "system" fn on_moved(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    if let Some(a) = app() {
        a.flow_windows_moved(Instant::now());
        for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
            d.check_overlap();
        }
    }
}

fn start_file() -> std::path::PathBuf {
    vitral_core::paths::data_dir().join("inicios.txt")
}

/// Conta mais uma abertura e devolve quantas seguidas falharam antes desta.
fn start_count() -> u32 {
    let n = std::fs::read_to_string(start_file()).ok().and_then(|s| s.trim().parse::<u32>().ok()).unwrap_or(0);
    let _ = std::fs::write(start_file(), (n + 1).to_string());
    n
}

/// A abertura deu certo: zera a contagem de falhas.
fn started_ok() {
    let _ = std::fs::write(start_file(), "0");
}

unsafe extern "system" fn dock_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
        let Some(d) = a.dock.iter_mut().chain(&mut a.extra_docks).find(|d| d.hwnd == hwnd || d.is_edge(hwnd)) else { return DefWindowProcW(hwnd, msg, wp, lp) };
        if d.hwnd != hwnd {
            // Faixinha da borda de outro monitor.
            return d.handle_edge(hwnd, msg).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if msg == WM_PAINT {
            let _ = ValidateRect(Some(hwnd), None);
            d.dirty = true;
            return LRESULT(0);
        }
        let (r, req) = d.handle(msg, wp, lp, &mut a.settings);
        a.on_dock_request(req);
        if matches!(msg, WM_LBUTTONUP | WM_RBUTTONUP | 0x0233 /* WM_DROPFILES */) || msg == crate::droptarget::WM_APP_DOCK_DROP {
            a.sync_dock_pins();
        }
        r.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
    }
}

/// Janelas de vidro avulsas: a barra superior, o painel aberto e a dica.
unsafe extern "system" fn panel_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
        if msg == WM_PAINT {
            let _ = ValidateRect(Some(hwnd), None);
            if let Some(b) = &mut a.topbar {
                b.dirty = true;
            }
            if let Some(l) = &mut a.launcher {
                l.dirty = true;
            }
            crate::preferences::invalidate();
            crate::convwheel::invalidate();
            crate::assistant::invalidate();
            crate::quicklook::invalidate();
            crate::welcome::invalidate();
            crate::miniplayer::invalidate();
            crate::explorer::invalidate();
            crate::overview::invalidate();
            return LRESULT(0);
        }
        if crate::overview::owns(hwnd) {
            return crate::overview::handle(hwnd, msg, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if crate::dockcard::hwnd() == Some(hwnd) {
            if crate::dockcard::clicked(msg) {
                a.card_clicked();
                return LRESULT(0);
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        if crate::preferences::hwnd() == Some(hwnd) {
            return crate::preferences::handle(msg, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if crate::convwheel::hwnd() == Some(hwnd) {
            return crate::convwheel::handle(msg, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if crate::miniplayer::hwnd() == Some(hwnd) {
            let gpu = a.gfx.as_ref().map(|g| &g.gpu);
            let (r, out) = crate::miniplayer::handle(msg, wp, lp, gpu);
            for o in out {
                a.on_mini(o);
            }
            return r.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if crate::explorer::hwnd() == Some(hwnd) {
            let gpu = a.gfx.as_ref().map(|g| &g.gpu);
            let (r, out) = crate::explorer::handle(msg, wp, lp, gpu);
            for o in out {
                a.on_explorer(o);
            }
            return r.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if crate::quicklook::hwnd() == Some(hwnd) {
            let gpu = a.gfx.as_ref().map(|g| &g.gpu);
            return crate::quicklook::handle(msg, wp, gpu).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if crate::welcome::hwnd() == Some(hwnd) {
            let (r, out) = crate::welcome::handle(msg, wp, lp);
            for o in out {
                a.on_welcome(o);
            }
            return r.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if crate::assistant::hwnd() == Some(hwnd) {
            let (r, out) = crate::assistant::handle(msg, wp, lp);
            for o in out {
                a.on_assistant(o);
            }
            return r.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if a.switcher.as_ref().is_some_and(|s| s.hwnd() == Some(hwnd)) {
            if a.switcher_busy {
                // No meio do desenho do Alt+Tab: não mexe nele agora.
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            let Some(s) = a.switcher.as_mut() else { return DefWindowProcW(hwnd, msg, wp, lp) };
            let (r, pick, empty) = s.handle(msg, lp);
            if let Some(h) = pick {
                a.end_switch(Some(h));
            } else if empty {
                a.end_switch(None);
            }
            return r.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if a.launcher.as_ref().is_some_and(|l| l.hwnd() == hwnd) {
            if let Some(r) = a.handle_launcher(msg, wp, lp) {
                return r;
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
            if d.preview_hwnd() == Some(hwnd) {
                return d.handle_preview(msg, wp, lp).unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
            }
        }
        let Some(b) = a.topbar.as_mut() else { return DefWindowProcW(hwnd, msg, wp, lp) };
        if b.hwnd == hwnd {
            let gpu = a.gfx.as_ref().map(|g| &g.gpu);
            let (r, req) = b.handle(msg, wp, lp, gpu, a.tray.as_deref(), a.volume.as_ref(), &mut a.settings);
            a.on_bar_request(req);
            return r.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp));
        }
        if b.panel_hwnd() == Some(hwnd) {
            let (r, req) = b.handle_panel(msg, wp, lp, a.volume.as_ref(), a.prod.as_mut(), &mut a.settings);
            a.on_bar_request(req);
            if let Some(r) = r {
                return r;
            }
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Lê o texto de um WM_COPYDATA: "agente\x1fnome\x1festado\x1ftexto".
fn parse_copydata(cds: &COPYDATASTRUCT) -> Option<Vec<String>> {
    if cds.dwData != crate::COPYDATA_MAGIC || cds.lpData.is_null() || cds.cbData > 64 * 1024 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize) };
    let s = String::from_utf8_lossy(bytes);
    Some(s.split('\x1f').map(|p| p.chars().take(2000).collect()).collect())
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NULL {
        return LRESULT(0);
    }
    unsafe {
        let Some(a) = app() else { return DefWindowProcW(hwnd, msg, wp, lp) };
        if a.hwnd != hwnd {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        match msg {
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                a.dirty = true;
                LRESULT(0)
            }
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // Digitando uma nota na ilha.
            WM_KEYDOWN if a.note_focus => {
                let vk = wp.0 as u16;
                let ctrl = windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x11) < 0;
                if vk == 0x46 && ctrl {
                    a.toggle_note_search();
                    return LRESULT(0);
                }
                if vk == 0x1B {
                    if a.note_query.is_some() {
                        a.toggle_note_search();
                    } else {
                        a.finish_note();
                    }
                    return LRESULT(0);
                }
                if let Some(q) = &mut a.note_query {
                    match q.key(vk, hwnd) {
                        crate::textedit::KeyResult::Changed => a.note_scroll = 0,
                        crate::textedit::KeyResult::Enter => {
                            if let Some(&id) = a.note_matches().first() {
                                a.open_note(id);
                            }
                        }
                        _ => {}
                    }
                    a.dirty = true;
                    return LRESULT(0);
                }
                if let Some(ed) = &mut a.note_edit {
                    if ed.key(vk, hwnd) == crate::textedit::KeyResult::Changed {
                        a.commit_note();
                    }
                }
                a.dirty = true;
                LRESULT(0)
            }
            WM_CHAR if a.note_focus => {
                let mut changed = false;
                if let Some(ch) = char::from_u32(wp.0 as u32) {
                    if ch == '\r' || (ch < ' ' && a.note_query.is_some()) {
                        // O Enter já virou nova linha no WM_KEYDOWN (ou abriu a nota achada).
                    } else if let Some(q) = &mut a.note_query {
                        if q.char(ch) {
                            a.note_scroll = 0;
                        }
                    } else if let Some(ed) = &mut a.note_edit {
                        changed = ed.char(ch);
                    }
                }
                if changed {
                    a.commit_note();
                }
                a.dirty = true;
                LRESULT(0)
            }
            WM_ACTIVATE if (wp.0 & 0xffff) as u32 == WA_INACTIVE && a.note_focus => {
                a.finish_note();
                LRESULT(0)
            }
            0x0233 /* WM_DROPFILES */ => {
                // Arquivos soltos na ilha: roda de conversão (com "Guardar" na prateleira, se a busca
                // estiver ligada); com o conversor desligado, vão direto para a prateleira.
                let files = crate::shelf::dropped(wp.0);
                if !files.is_empty() && a.settings.get_bool("conversor", true) {
                    let mut at = POINT::default();
                    let _ = GetCursorPos(&mut at);
                    let shelf = a.search.is_some();
                    a.open_converter(files, at, shelf, false);
                } else {
                    a.shelf_add(files);
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let x = (lp.0 & 0xffff) as i16 as f32;
                let y = ((lp.0 >> 16) & 0xffff) as i16 as f32;
                a.cursor = Some((x, y));
                if !a.tracking {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    a.tracking = TrackMouseEvent(&mut tme).is_ok();
                }
                a.island.set_hovered(true, Instant::now());
                if a.island.kind == Kind::Expanded {
                    a.dirty = true;
                    // Arrastando com o botão apertado: volume e brilho seguem o mouse.
                    if wp.0 & 1 != 0 {
                        match a.island.view() {
                            crate::island::Tab::Controls => {
                                a.drag_controls(x, y, false);
                            }
                            crate::island::Tab::Music => {
                                let l = draw::media_layout(a.body_shape(), a.scale);
                                // Segurando o marcador do progresso: ele segue o mouse.
                                if a.seek_drag.is_some() {
                                    a.seek_drag = Some(((x - l.bar.left) / (l.bar.right - l.bar.left)).clamp(0.0, 1.0));
                                    return LRESULT(0);
                                }
                                // Capa arrastada para fora da ilha: vira o mini player.
                                if let Some((sx, sy, false)) = a.art_drag {
                                    if (x - sx).hypot(y - sy) > 36.0 * a.scale {
                                        a.art_drag = Some((sx, sy, true));
                                        let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                                        let mut p = POINT::default();
                                        let _ = GetCursorPos(&mut p);
                                        a.toggle_mini(Some(p));
                                    }
                                    return LRESULT(0);
                                }
                                if draw::hit(&l.vol_hit, x, y) && a.settings.get_bool("player_volume_app", false) && a.player_vol.is_some() {
                                    a.set_player_vol(Some(((x - l.vol_bar.left) / (l.vol_bar.right - l.vol_bar.left)).clamp(0.0, 1.0)), None);
                                } else if draw::hit(&l.vol_hit, x, y) {
                                    if let Some(v) = &a.volume {
                                        v.set(((x - l.vol_bar.left) / (l.vol_bar.right - l.vol_bar.left)).clamp(0.0, 1.0));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                LRESULT(0)
            }
            WM_MOUSELEAVE_ => {
                a.tracking = false;
                a.cursor = None;
                a.island.set_hovered(false, Instant::now());
                a.dirty = true;
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let x = (lp.0 & 0xffff) as i16 as f32;
                let y = ((lp.0 >> 16) & 0xffff) as i16 as f32;
                // Pegou a capa: se arrastar para fora, vira o mini player.
                if a.island.kind == Kind::Expanded && a.island.view() == crate::island::Tab::Music && a.island.has_media {
                    let l = draw::media_layout(a.body_shape(), a.scale);
                    if draw::hit(&l.art, x, y) {
                        a.art_drag = Some((x, y, false));
                        windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
                    } else if draw::hit(&l.bar_hit, x, y) && a.media_info.as_ref().is_some_and(|i| i.can_seek && i.duration.as_secs() > 0) {
                        // Pegou a barra do progresso: arrasta até onde quiser e solta.
                        a.seek_drag = Some(((x - l.bar.left) / (l.bar.right - l.bar.left)).clamp(0.0, 1.0));
                        windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
                        a.dirty = true;
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let x = (lp.0 & 0xffff) as i16 as f32;
                let y = ((lp.0 >> 16) & 0xffff) as i16 as f32;
                if let Some((_, _, turned)) = a.art_drag.take() {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                    if turned {
                        return LRESULT(0);
                    }
                }
                if let Some(f) = a.seek_drag.take() {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                    a.seek_to_frac(f);
                    return LRESULT(0);
                }
                if a.click_flow_popup(x, y) || a.click_reminder_popup(x, y) || a.click_tabs(x, y) || a.click_agents(x, y) || a.click_activities(x, y) || a.click_media(x, y) || a.click_home(x, y) {
                    return LRESULT(0);
                }
                if let Some((Popup::Drive { letter, connected: true, .. }, _)) = &a.island.popup {
                    crate::apps::launch(&format!("{letter}:\\"));
                    a.island.popup = None;
                    a.dirty = true;
                    return LRESULT(0);
                }
                if a.island.kind != Kind::Expanded {
                    a.island.open_now();
                    a.dirty = true;
                }
                LRESULT(0)
            }
            WM_MBUTTONUP => {
                // Botão do meio na pílula: fixa (ou solta) a atividade que está na frente.
                if let Some(k) = a.island.activities().first().copied() {
                    a.island.toggle_pin(k);
                    a.dirty = true;
                }
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                if a.island.agents_panel {
                    a.page_agents((((wp.0 >> 16) & 0xffff) as i16) < 0);
                    return LRESULT(0);
                }
                // Rodinha sobre a lista de notas: rola as notas (em vez de mudar o volume).
                if a.scroll_notes((((wp.0 >> 16) & 0xffff) as i16) < 0) {
                    return LRESULT(0);
                }
                // Shift + rodinha: troca a atividade que aparece na frente.
                if (wp.0 & 0x0004) != 0 /* MK_SHIFT */ {
                    if a.island.cycle((((wp.0 >> 16) & 0xffff) as i16) < 0) {
                        a.dirty = true;
                    }
                    return LRESULT(0);
                }
                // Rodinha sobre a barra de progresso: anda 5 s na música.
                if a.island.kind == Kind::Expanded && a.island.view() == crate::island::Tab::Music {
                    if let Some((cx, cy)) = a.cursor {
                        let l = draw::media_layout(a.body_shape(), a.scale);
                        if draw::hit(&l.bar_hit, cx, cy) {
                            a.seek_by(if (((wp.0 >> 16) & 0xffff) as i16) > 0 { 5.0 } else { -5.0 });
                            return LRESULT(0);
                        }
                    }
                }
                // Rodinha sobre a ilha: volume (2% por "clique" da rodinha).
                let delta = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
                if let Some(v) = &a.volume {
                    if let Some((level, _)) = v.get() {
                        v.set(((level * 50.0).round() + delta) / 50.0);
                    }
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                a.show_menu();
                LRESULT(0)
            }
            WM_WINDOWPOSCHANGED => {
                a.on_window_moved();
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DPICHANGED => {
                a.dpi = (wp.0 & 0xffff) as f32 / 96.0;
                a.apply_scale();
                LRESULT(0)
            }
            WM_DISPLAYCHANGE => {
                log::info!("configuração de monitores mudou");
                // O Explorer rearruma os ícones quando um monitor sai ou volta: espera ele terminar
                // e devolve o arranjo guardado para esta combinação de monitores.
                a.desk_display_change = Some(Instant::now());
                // Uma demonstração ao lado do Vitral de verdade não mexe nas janelas da pessoa.
                if !crate::options::side_demo() {
                    let _ = SetTimer(Some(hwnd), TIMER_DESK_RESTORE, 4000, None);
                }
                // Chegam vários avisos seguidos (um por monitor e por mudança de tamanho). Cada um
                // recomeça a espera, mas nunca por mais de 2 s.
                if !sys::monitors().contains(&a.hmon) {
                    a.hmon = sys::primary_monitor();
                }
                let first = *a.display_since.get_or_insert_with(Instant::now);
                if first.elapsed() < Duration::from_secs(2) {
                    let _ = SetTimer(Some(hwnd), TIMER_DISPLAY, DISPLAY_SETTLE_MS, None);
                }
                LRESULT(0)
            }
            WM_TIMECHANGE => {
                a.flow_clock_changed();
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                if wp.0 as u32 == PBT_APMPOWERSTATUSCHANGE {
                    a.on_power_change();
                }
                if wp.0 as u32 == PBT_APMRESUMEAUTOMATIC {
                    a.on_power_change();
                    a.flow_clock_changed();
                    a.night.reapply(&a.settings);
                    let _ = SetTimer(Some(hwnd), TIMER_RESUME, RESUME_MS, None);
                }
                if wp.0 as u32 == PBT_POWERSETTINGCHANGE {
                    let s = &*(lp.0 as *const POWERBROADCAST_SETTING);
                    if s.PowerSetting == GUID_BATTERY_PERCENTAGE_REMAINING || s.PowerSetting == GUID_ACDC_POWER_SOURCE {
                        a.on_power_change();
                    }
                    if s.PowerSetting == GUID_POWER_SAVING_STATUS && s.DataLength >= 1 {
                        let on = s.Data[0] != 0;
                        if on != a.battery_saver {
                            log::info!("economia de bateria: {on}");
                            a.battery_saver = on;
                            a.update_capture();
                        }
                    }
                    if s.PowerSetting == GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS && s.DataLength >= 4 {
                        let v = u32::from_le_bytes(std::ptr::read_unaligned(s.Data.as_ptr() as *const [u8; 4]));
                        // O primeiro aviso chega logo ao registrar: só guarda o valor.
                        if a.brightness.is_some_and(|old| old != v) {
                            a.island.show_popup(Popup::Brightness { level: v.min(100) as f32 / 100.0 }, Instant::now());
                            a.raise();
                            a.dirty = true;
                        }
                        a.brightness = Some(v);
                        if let Some(b) = &mut a.topbar {
                            b.brightness = Some(v.min(100));
                            b.on_panel_data();
                        }
                    }
                }
                LRESULT(1)
            }
            WM_HOTKEY => {
                match wp.0 as i32 {
                    HK_TOGGLE => a.toggle_hidden(),
                    HK_QUIT => PostQuitMessage(0),
                    HK_SEARCH => a.toggle_launcher(crate::launcher::Mode::Search),
                    HK_ASSIST => a.toggle_assistant(),
                    HK_MIC => a.toggle_mic(),
                    HK_BROWSER => a.toggle_browser(),
                    HK_PREFERENCES => a.open_preferences(),
                    HK_CONVERT => a.convert_selection(),
                    HK_QUICKLOOK => a.quick_look(),
                    explorerapp::HK_EXPLORER => a.open_explorer(None),
                    HK_CONTROL => {
                        a.toggle_control();
                    }
                    id if (HK_MEDIA..HK_MEDIA + 5).contains(&id) => a.media_key(id - HK_MEDIA),
                    HK_AI => {
                        let prev = GetForegroundWindow();
                        a.ai_text_begin(prev, usize::MAX);
                    }
                    HK_GAME_OVERLAY => a.toggle_game_overlay(),
                    HK_OVERVIEW => a.toggle_overview(),
                    id if (HK_DOCK..HK_DOCK + 9).contains(&id) => {
                        if let Some(d) = &mut a.dock {
                            d.open_nth((id - HK_DOCK) as usize);
                        }
                    }
                    id if (HK_DESK..HK_DESK + 9).contains(&id) => vitral_shell::vdesk::go_to((id - HK_DESK) as usize),
                    id if (HK_TILE..HK_TILE + crate::tiling::KEYS.len() as i32).contains(&id) => {
                        a.tiler.run(crate::tiling::KEYS[(id - HK_TILE) as usize].1);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_FULLSCREEN => {
                        a.check_fullscreen();
                        // Janela maximizada ou redimensionada sem arrastar (Win+seta, clique duplo no título):
                        // o modo inteligente do dock confere a cada 2 s.
                        for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
                            d.check_overlap();
                        }
                        crate::genie::prune();
                        a.sun_tick();
                        if a.settings.get("monitor") == Some("mouse") {
                            a.follow_mouse();
                        }
                        watchdog::busy(watchdog::Ui::Timers);
                        a.check_locks(false);
                        watchdog::busy(watchdog::Ui::Agenda);
                        a.check_event();
                        if a.agents.prune(Instant::now()) {
                            a.agents_changed();
                        }
                        watchdog::test_hang();
                        // Vigia da música: se travou, troca a thread e relê.
                        if a.media.as_mut().is_some_and(|m| m.check()) {
                            a.on_media();
                        }
                        watchdog::busy(watchdog::Ui::Taskbar);
                        a.sync_taskbar();
                        // O Explorer não estava pronto quando a barra foi escondida: vigia as janelas dele agora.
                        if a.taskbar_hidden && a.tray_hook.is_none() {
                            a.hook_tray();
                        }
                        if a.taskbar_hidden && TASKBAR_HIDING.load(Ordering::Acquire) == 0 {
                            if !vitral_shell::taskbar::state_file().exists() {
                                // O vigia devolveu a barra porque o Vitral demorou a responder (o atalho de
                                // emergência avisa por mensagem própria). Já respondendo: esconde de novo.
                                a.reclaim_taskbar();
                            } else if vitral_shell::taskbar::explorer_responsive() {
                                // O Explorer às vezes mostra a barra sozinho: esconde de novo.
                                // (Travado, esperar por ele travaria o Vitral junto: fica para o próximo giro.)
                                watchdog::busy(watchdog::Ui::Taskbar);
                                vitral_shell::taskbar::rehide_windows();
                                // Esta conversa com o Explorer pode levar segundos: fora da interface.
                                static AUTOHIDE_TICK: AtomicU32 = AtomicU32::new(0);
                                static ASKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                                if AUTOHIDE_TICK.fetch_add(1, Ordering::Relaxed) % 5 == 0 && !ASKING.swap(true, Ordering::AcqRel) {
                                    std::thread::spawn(|| {
                                        if vitral_shell::taskbar::ensure_autohide() {
                                            log::info!("barra do Windows tinha saído do ocultar automaticamente (reservava espaço na tela): ligado de novo");
                                        }
                                        ASKING.store(false, Ordering::Release);
                                    });
                                }
                                a.ensure_guard();
                            }
                        }
                    }
                    TIMER_CLOCK => a.dirty = true,
                    TIMER_ASSIST_REOPEN => {
                        let _ = KillTimer(Some(hwnd), TIMER_ASSIST_REOPEN);
                        a.apply_assistant();
                    }
                    TIMER_NIGHT => {
                        if !a.night.step(&a.settings) {
                            let _ = KillTimer(Some(hwnd), TIMER_NIGHT);
                        }
                    }
                    flowapp::TIMER_FLOW_TIME | flowapp::TIMER_FLOW_FX | flowapp::TIMER_FLOW_LAYOUT => a.flow_timer(wp.0),
                    cmdapp::TIMER_CMD_TRANSLATE | cmdapp::TIMER_CMD_AI | cmdapp::TIMER_CMD_SLEEP | cmdapp::TIMER_CMD_AWAKE | cmdapp::TIMER_CMD_CONVERT | cmdapp::TIMER_CMD_SNIP | cmdapp::TIMER_CMD_OCR => a.cmd_timer(wp.0),
                    TIMER_GAME_OVERLAY => a.update_game_overlay(),
                    TIMER_GOOGLE => {
                        let _ = KillTimer(Some(hwnd), TIMER_GOOGLE);
                        a.google_check();
                    }
                    TIMER_GOOGLE_SCAN => {
                        if a.google.as_ref().is_none_or(|g| !g.alive()) {
                            a.google_check();
                        }
                    }
                    TIMER_TOASTS => {
                        if a.toasts.as_ref().is_some_and(|t| !crate::toasts::host_alive(t.pid)) {
                            log::info!("notificações: o processo dos balões mudou; observando de novo");
                            a.toasts = None;
                            a.sync_toasts();
                        }
                    }
                    TIMER_TRIM => {
                        if !crate::browser::is_open() {
                            a.trim_memory();
                        }
                    }
                    TIMER_QUIT => PostQuitMessage(0),
                    TIMER_MUSIC_PULSE => a.music_pulse_tick(),
                    TIMER_SLEEP => a.sleep_tick(),
                    TIMER_WELCOME => {
                        let _ = KillTimer(Some(hwnd), TIMER_WELCOME);
                        a.open_welcome();
                    }
                    TIMER_THEME_FADE => {
                        if crate::appearance::fading() {
                            a.redraw_glass();
                        } else {
                            let _ = KillTimer(Some(hwnd), TIMER_THEME_FADE);
                            a.redraw_everything();
                        }
                    }
                    TIMER_ALT_NUMBERS => {
                        let _ = KillTimer(Some(hwnd), TIMER_ALT_NUMBERS);
                        // Só se o Alt continua apertado (e nada de Alt+Tab aberto).
                        if windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x12) < 0 && a.switcher.is_none() {
                            if let Some(d) = &mut a.dock {
                                d.set_numbers(true);
                            }
                        }
                    }
                    TIMER_DOCK => {
                        for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
                            d.check_overlap();
                        }
                    }
                    TIMER_GENIE_BACK => {
                        let _ = KillTimer(Some(hwnd), TIMER_GENIE_BACK);
                        a.genie_demo_back();
                    }
                    TIMER_BAR => {
                        watchdog::busy(watchdog::Ui::Bar);
                        // Áreas de trabalho e espaço reservado são perguntas ao Explorer: com ele travado,
                        // pula este segundo em vez de travar junto (a barra do Windows voltaria pelo vigia).
                        let mut steps = crate::health::Steps::new("giro da barra");
                        let explorer_ok = vitral_shell::taskbar::explorer_responsive();
                        steps.done("Explorer");
                        if let Some(t) = &mut a.tray {
                            let pruned = t.prune();
                            // Enquanto outra janela "Shell_TrayWnd" estava na frente, os ícones novos
                            // foram só para o Explorer: copia de lá daqui a pouco. Além disso, uma
                            // conferida a cada minuto pega o que escapou de outro jeito.
                            let mut import = t.take_missed() || (!a.game_mode && a.bar_ticks % 30 == 29);
                            if !t.is_first() {
                                t.reassert();
                                import = true;
                            }
                            if import && explorer_ok {
                                let _ = SetTimer(Some(hwnd), TIMER_TRAY_IMPORT, 1500, None);
                            }
                            if pruned {
                                if let Some(b) = &mut a.topbar {
                                    b.dirty = true;
                                }
                            }
                        }
                        steps.done("bandeja");
                        if a.game_mode {
                            // Modo jogo: nada de relógio, CPU, IAs ou avisos enquanto joga.
                            return LRESULT(0);
                        }
                        if let Some(b) = &mut a.topbar {
                            b.tick();
                            steps.done("idioma e consumo");
                            if explorer_ok {
                                watchdog::busy(watchdog::Ui::Desks);
                                b.check_desks();
                                watchdog::busy(watchdog::Ui::Bar);
                            }
                        }
                        a.desk_popup();
                        steps.done("áreas de trabalho");
                        // Pedir o espaço de novo não adiantou (acontece depois que os monitores mudam):
                        // refaz a barra, no máximo a cada 10 min.
                        if explorer_ok && a.topbar.as_mut().is_some_and(|b| b.check_reserved()) {
                            static REBUILT: AtomicU32 = AtomicU32::new(0);
                            let now = (windows::Win32::System::SystemInformation::GetTickCount64() / 1000) as u32;
                            let last = REBUILT.load(Ordering::Relaxed);
                            if last == 0 || now.wrapping_sub(last) > 600 {
                                REBUILT.store(now.max(1), Ordering::Relaxed);
                                log::warn!("barra superior: o espaço reservado não voltou; refazendo a barra");
                                a.stop_topbar();
                                a.start_topbar();
                            }
                        }
                        steps.done("espaço reservado");
                        if let Some(b) = &mut a.topbar {
                            b.refresh_ai();
                            b.refresh_dev();
                            for (name, text) in b.take_ai_alerts() {
                                a.island.show_popup(Popup::Agent { name, working: false, text }, Instant::now());
                                a.dirty = true;
                            }
                        }
                        steps.done("IAs e portas");
                        // O Windows avisa quando a conexão muda; isto só acompanha a força do sinal.
                        a.bar_ticks = a.bar_ticks.wrapping_add(1);
                        if a.bar_ticks % 30 == 0 {
                            // Rede de segurança: uma leitura barata por minuto.
                            a.on_power_change();
                        }
                        if a.bar_ticks % 15 == 0 {
                            if let Some(n) = &a.net {
                                n.refresh();
                            }
                        }
                        steps.done("rede");
                        if let Some(p) = &mut a.prod {
                            if a.opts.demo.is_none() {
                                p.tick(&mut a.settings);
                            }
                            p.save_store();
                        }
                        steps.done("clima, agenda e tarefas");
                    }
                    TIMER_PROD => a.check_reminders(),
                    TIMER_TRAY_IMPORT => {
                        let _ = KillTimer(Some(hwnd), TIMER_TRAY_IMPORT);
                        if let Some(t) = a.tray.as_deref_mut() {
                            let n = t.import_from_explorer();
                            if n > 0 {
                                log::info!("bandeja: {n} ícone(s) copiados da bandeja do Explorer");
                            }
                        }
                    }
                    TIMER_HEALTH => {
                        let ram = process_stats::memory().private_working_set as f32 / 1048576.0;
                        let cpu = a.health_cpu.sample() as f32;
                        a.health.push(ram, cpu);
                        // A placa sossegou: volta o vidro ao vivo.
                        if a.gfx_calm() && a.gfx_resets.last().is_some_and(|t| t.elapsed() >= CALM_WINDOW) {
                            log::info!("a placa de vídeo sossegou: vidro ao vivo de volta");
                            a.gfx_resets.clear();
                            a.update_capture();
                            a.redraw_everything();
                        }
                        a.check_version(false);
                        // Guarda o arranjo dos ícones (por combinação de monitores), menos logo depois
                        // de um monitor sair ou voltar, quando o Explorer pode estar rearrumando.
                        let calm = a.desk_display_change.is_none_or(|t| t.elapsed() > Duration::from_secs(120));
                        if a.settings.get_bool("icones_voltar_monitores", true) && calm {
                            save_desktop_layout();
                        }
                        if a.settings.get_bool("janelas_voltar_monitores", true) && calm {
                            crate::winplaces::snapshot(&crate::deskicons::monitors_key());
                        }
                        let days = a.settings.get("temporaria_dias").and_then(|d| d.parse().ok()).unwrap_or(7u64);
                        crate::deskgroups::maybe_clean(&a.settings.get("pasta_temporaria").unwrap_or_default(), days);
                    }
                    TIMER_DESK_NEW => {
                        let _ = KillTimer(Some(hwnd), TIMER_DESK_NEW);
                        if crate::deskgroups::place_new().is_none() {
                            // Ainda digitando o nome: tenta de novo daqui a pouco.
                            let _ = SetTimer(Some(hwnd), TIMER_DESK_NEW, 2000, None);
                        }
                    }
                    TIMER_DESK_RESTORE => {
                        let _ = KillTimer(Some(hwnd), TIMER_DESK_RESTORE);
                        a.apply_screen_profile();
                        if a.settings.get_bool("janelas_voltar_monitores", true) {
                            let n = crate::winplaces::restore(&crate::deskicons::monitors_key());
                            if n > 0 {
                                log::info!("monitores: {n} janela(s) de volta ao lugar");
                            }
                        }
                        if a.settings.get_bool("icones_voltar_monitores", true) && crate::deskicons::has_layout() {
                            if let Some(n) = crate::deskicons::restore_layout() {
                                log::info!("área de trabalho: {n} ícone(s) de volta ao arranjo destes monitores");
                            }
                        }
                    }
                    TIMER_DISPLAY => {
                        let _ = KillTimer(Some(hwnd), TIMER_DISPLAY);
                        a.display_since = None;
                        a.display_settled();
                    }
                    TIMER_RESUME => {
                        let _ = KillTimer(Some(hwnd), TIMER_RESUME);
                        a.on_resumed();
                    }
                    TIMER_GFX_RETRY => {
                        let _ = KillTimer(Some(hwnd), TIMER_GFX_RETRY);
                        if a.gfx_lost.is_some() {
                            a.retry_graphics();
                        }
                    }
                    TIMER_CAPTURE_RETRY => {
                        let _ = KillTimer(Some(hwnd), TIMER_CAPTURE_RETRY);
                        a.update_capture();
                    }
                    TIMER_STRESS => a.stress_step(),
                    TIMER_CAPTURE_LATER => {
                        let _ = KillTimer(Some(hwnd), TIMER_CAPTURE_LATER);
                        a.capture_deferred = false;
                        let _ = PostMessageW(Some(hwnd), WM_APP_CAPTURE, WPARAM(0), LPARAM(0));
                    }
                    TIMER_RULES => {
                        let _ = KillTimer(Some(hwnd), TIMER_RULES);
                        for h in std::mem::take(&mut a.rule_pending) {
                            a.rules.apply(HWND(h as *mut _));
                        }
                    }
                    TIMER_PASTE => match a.paste_to {
                        Some((target, tries)) if GetForegroundWindow() != target && tries > 0 => {
                            let _ = SetForegroundWindow(target);
                            a.paste_to = Some((target, tries - 1));
                        }
                        Some((target, _)) => {
                            let _ = KillTimer(Some(hwnd), TIMER_PASTE);
                            a.paste_to = None;
                            if GetForegroundWindow() == target {
                                crate::launcher::send_paste();
                            } else {
                                log::info!("busca: a janela de antes não voltou para a frente; o texto ficou copiado");
                            }
                        }
                        None => {
                            let _ = KillTimer(Some(hwnd), TIMER_PASTE);
                        }
                    },
                    TIMER_STARTED_OK => {
                        let _ = KillTimer(Some(hwnd), TIMER_STARTED_OK);
                        started_ok();
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_COPYDATA => {
                let cds = &*(lp.0 as *const COPYDATASTRUCT);
                if let Some(parts) = parse_copydata(cds) {
                    if parts.first().map(|s| s.as_str()) == Some("converter") && parts.len() >= 2 {
                        let files: Vec<PathBuf> = parts[1..].iter().filter(|p| !p.is_empty()).map(PathBuf::from).collect();
                        if a.settings.get_bool("conversor", true) {
                            let mut at = POINT::default();
                            let _ = GetCursorPos(&mut at);
                            a.open_converter(files, at, false, true);
                        }
                        return LRESULT(1);
                    }
                    if parts.first().map(|s| s.as_str()) == Some("app") && parts.len() >= 3 {
                        a.add_app(Path::new(&parts[2]), parts[1] == "1");
                        return LRESULT(1);
                    }
                    if parts.first().map(|s| s.as_str()) == Some("agente") && parts.len() >= 3 {
                        let text = parts.get(3).map(|s| s.as_str()).unwrap_or("");
                        let project = parts.get(4).map_or("", String::as_str);
                        let session = parts.get(5).map_or("", String::as_str);
                        a.on_agent(&parts[1], &parts[2], text, project, session);
                        return LRESULT(1);
                    }
                }
                LRESULT(0)
            }
            crate::convwheel::WM_APP_CONV => {
                match wp.0 {
                    crate::convwheel::SHELF if lp.0 != 0 => {
                        let files = *Box::from_raw(lp.0 as *mut Vec<PathBuf>);
                        a.shelf_add(files);
                    }
                    crate::convwheel::BACKGROUND if lp.0 != 0 => {
                        let event = *Box::from_raw(lp.0 as *mut crate::convwheel::Background);
                        if event.active().is_some_and(|info| a.island.start_conversion(info)) {
                            a.dirty = true;
                        }
                    }
                    crate::convwheel::PROGRESS => {
                        let (job, permille) = crate::convwheel::unpack_progress(lp.0);
                        if a.island.update_conversion(job, permille) {
                            a.dirty = true;
                        }
                    }
                    crate::convwheel::DONE if lp.0 != 0 => {
                        let o = *Box::from_raw(lp.0 as *mut crate::convwheel::Outcome);
                        let cleared = a.island.finish_conversion(o.job);
                        if let (Ok(files), false) = (&o.result, o.cancelled) {
                            if !files.is_empty() {
                                a.flow_event(crate::flow::Trigger::Conversion, Payload::Files(files.clone()));
                            }
                        }
                        if !crate::convwheel::finished(&o) {
                            // A roda já fechou: avisa na ilha.
                            let text = match &o.result {
                                Ok(_) if o.cancelled => vitral_core::i18n::tr("Cancelado").into_owned(),
                                Ok(files) => {
                                    let name = files.first().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                    format!("{} {name}", vitral_core::i18n::tr("Pronto:"))
                                }
                                Err(m) => vitral_core::i18n::tr(m).into_owned(),
                            };
                            a.island.show_popup(Popup::Agent { name: "Conversor".into(), working: false, text }, Instant::now());
                            a.dirty = true;
                        } else if cleared {
                            a.dirty = true;
                        }
                    }
                    _ => {
                        if let Some(g) = &a.gfx {
                            g.gpu.trim();
                        }
                        a.sync_regions();
                    }
                }
                LRESULT(0)
            }
            crate::preferences::WM_APP_PREFERENCE => {
                if wp.0 == crate::preferences::UNDO {
                    a.undo_preference();
                } else if (crate::preferences::FLOW_RULE..crate::preferences::CLOSED).contains(&wp.0) {
                    a.flow_pref(wp.0, lp);
                } else if wp.0 == crate::preferences::CLOSED {
                    a.pref_undo.clear();
                    // Fechou pelo X ou Esc: devolve a memória de vídeo e esquece a área na captura.
                    a.flow_prefs_closed();
                    if let Some(g) = &a.gfx {
                        g.gpu.trim();
                    }
                    a.sync_regions();
                } else if crate::preferences::is_open() {
                    if let Some(action) = crate::preferences::Action::from_id(wp.0) {
                        a.apply_preference_tracked(action);
                    }
                }
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                a.refresh_appearance();
                a.sync_preferences();
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            m if m == WM_APP_VOLUME => {
                let level = wp.0 as f32 / 1000.0;
                log::debug!("volume: {:.0}%{}", level * 100.0, if lp.0 != 0 { " (mudo)" } else { "" });
                a.island.show_popup(Popup::Volume { level, muted: lp.0 != 0 }, Instant::now());
                if a.only_island {
                    // O aviso do Windows nasce na primeira tecla de volume: esconde de novo.
                    crate::sys::windows_volume_osd(false);
                }
                if let Some(b) = &mut a.topbar {
                    b.set_volume(Some((level, lp.0 != 0)));
                }
                a.raise();
                a.dirty = true;
                LRESULT(0)
            }
            m if m == WM_APP_AUDIO_DEVICE && wp.0 == vitral_system::volume::DEVICE_ARRIVED => {
                let id = *Box::from_raw(lp.0 as *mut String);
                a.flow_audio_arrived(id);
                LRESULT(0)
            }
            m if m == WM_APP_AUDIO_DEVICE => {
                watchdog::busy(watchdog::Ui::Sound);
                if let Some(v) = &mut a.volume {
                    v.reattach();
                    if let Some(d) = v.device() {
                        // O Windows avisa a mesma troca mais de uma vez: mostra só uma.
                        let now = Instant::now();
                        if a.last_audio_device.as_ref().is_some_and(|(n, t)| *n == d.name && now.duration_since(*t) < Duration::from_secs(2)) {
                            return LRESULT(0);
                        }
                        a.last_audio_device = Some((d.name.clone(), now));
                        if let Some(b) = &mut a.topbar {
                            b.audio_changed();
                        }
                        log::info!("som saindo por: {} (bateria {:?})", d.name, d.battery);
                        a.island.show_popup(Popup::Device { name: d.name, battery: d.battery, connected: true }, Instant::now());
                        a.raise();
                        a.dirty = true;
                    }
                }
                LRESULT(0)
            }
            m if m == crate::phone::WM_APP_PHONE => {
                a.phone_message(wp.0);
                LRESULT(0)
            }
            m if m == WM_APP_PRIVACY => {
                if let Some(p) = &a.privacy {
                    let st = p.state();
                    a.island.camera = st.camera.is_some();
                    a.island.mic = st.mic.is_some();
                    a.island.set_call(st.mic.as_deref(), Instant::now());
                    a.island.mic_muted = vitral_system::mic::is_muted().unwrap_or(false);
                    a.dirty = true;
                    a.on_mic_use(st.mic, st.mic_id);
                    let meeting = a.island.camera || a.island.mic;
                    a.flow_meeting(meeting);
                }
                LRESULT(0)
            }
            m if m == WM_APP_LYRICS => {
                a.on_lyrics(wp.0);
                LRESULT(0)
            }
            m if m == WM_APP_MEDIA => {
                a.on_media();
                LRESULT(0)
            }
            m if m == WM_APP_CAPTURE => {
                // Fundo mudando sem parar atrás do vidro (vídeo, texto rolando): depois de 1 s assim,
                // no máximo 4 redesenhos por segundo. Mudanças curtas (arrastar uma janela) seguem
                // na taxa do monitor. O que fica para depois se acumula (áreas tocadas) até lá.
                let since = a.capture_last.elapsed();
                if since > Duration::from_millis(500) {
                    a.capture_burst = Instant::now();
                }
                if since < CAPTURE_MIN_GAP && a.capture_burst.elapsed() > Duration::from_secs(1) {
                    if !a.capture_deferred {
                        a.capture_deferred = true;
                        let wait = (CAPTURE_MIN_GAP - since).as_millis().max(10) as u32;
                        let _ = SetTimer(Some(hwnd), TIMER_CAPTURE_LATER, wait, None);
                    }
                    return LRESULT(0);
                }
                a.capture_last = Instant::now();
                if let Some(c) = &a.capture {
                    c.acknowledge();
                }
                // Só redesenha quem tem algo mudando atrás.
                let mask = a.capture.as_ref().map_or(u64::MAX, |c| c.take_touched());
                let hit = |s: Owner| mask == u64::MAX || a.region_owner.iter().enumerate().any(|(i, o)| *o == s && i < 64 && mask & (1 << i) != 0);
                let (island, dock, bar) = (hit(Owner::Island), hit(Owner::Dock), hit(Owner::Bar));
                if island {
                    a.bg_dirty = true;
                }
                if dock {
                    for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
                        d.on_capture();
                    }
                }
                if let (true, Some(b)) = (bar, &mut a.topbar) {
                    b.mark_bg_dirty();
                }
                if let (true, Some(l)) = (hit(Owner::Launcher), &mut a.launcher) {
                    l.win.bg_dirty = true;
                    l.dirty = true;
                }
                if hit(Owner::Prefs) {
                    crate::preferences::mark_bg_dirty();
                }
                if hit(Owner::Assist) {
                    crate::assistant::mark_bg_dirty();
                }
                if hit(Owner::Conv) {
                    crate::convwheel::mark_bg_dirty();
                }
                if hit(Owner::Mini) {
                    crate::miniplayer::mark_bg_dirty();
                }
                if let (true, Some(s)) = (hit(Owner::Switcher), &mut a.switcher) {
                    if let Some(w) = s.win_mut() {
                        w.bg_dirty = true;
                    }
                    s.dirty = true;
                }
                LRESULT(0)
            }
            m if m == traymod::WM_APP_TRAY => {
                if let Some(b) = &mut a.topbar {
                    b.dirty = true;
                }
                LRESULT(0)
            }
            m if m == crate::keyhook::WM_APP_SWITCH => {
                if wp.0 == crate::keyhook::CMD_LOCK {
                    a.check_locks(true);
                } else {
                    a.on_switch(wp.0);
                }
                LRESULT(0)
            }
            m if m == crate::activity::WM_APP_TASKS => {
                match wp.0 {
                    crate::activity::TASKS => {
                        let tasks = *Box::from_raw(lp.0 as *mut Vec<crate::activity::Task>);
                        if a.island_activities {
                            a.on_tasks(tasks);
                        }
                    }
                    crate::activity::BATTERIES => {
                        let list = *Box::from_raw(lp.0 as *mut Vec<(String, u8)>);
                        if a.island_activities {
                            a.on_batteries(list);
                        }
                    }
                    crate::activity::IMAGE => {
                        let path = *Box::from_raw(lp.0 as *mut PathBuf);
                        a.flow_event(crate::flow::Trigger::Image, Payload::Image(path));
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_DEVICECHANGE => {
                a.on_device_change(wp.0 as u32, lp);
                LRESULT(1)
            }
            m if m == crate::launcher::WM_APP_SEARCH_DATA => {
                if let (Some(l), Some(d)) = (&mut a.launcher, &a.search) {
                    l.rebuild_keep(d);
                }
                LRESULT(0)
            }
            m if m == crate::apps::WM_APP_LAUNCH_FAILED => {
                for (target, name, code) in crate::apps::take_failures() {
                    for d in a.dock.iter_mut().chain(&mut a.extra_docks) {
                        d.launch_failed(&target);
                    }
                    a.cmd_popup(crate::text::trf("Não abriu: {}", &name), vitral_core::i18n::tr(crate::apps::failure_reason(code)).into_owned());
                }
                LRESULT(0)
            }
            m if m == crate::genie::WM_APP_GENIE => {
                crate::genie::on_shot(a.gfx.as_ref().map(|g| &g.gpu), wp, lp);
                LRESULT(0)
            }
            m if m == crate::explorer::WM_APP_OPEN => {
                let path = (lp.0 != 0).then(|| *Box::from_raw(lp.0 as *mut PathBuf));
                a.open_explorer(path);
                LRESULT(0)
            }
            m if m == crate::updates::WM_APP_UPDATE => {
                a.on_version_answer(wp.0 != 0);
                LRESULT(0)
            }
            m if m == crate::filetools::WM_APP_TOOL_DONE => {
                for (title, text, report) in crate::filetools::take_done() {
                    a.cmd_popup(title, text);
                    if let Some(r) = report {
                        crate::apps::launch(&r.to_string_lossy());
                    }
                }
                LRESULT(0)
            }
            m if m == crate::recorder::WM_APP_REC_DONE => {
                use vitral_core::i18n::tr;
                match crate::recorder::take_result() {
                    Some(Ok(path)) => {
                        log::info!("gravação salva: {}", path.display());
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        a.cmd_popup(tr("Gravação salva em Vídeos › VitralNT").into_owned(), name);
                        let _ = std::os::windows::process::CommandExt::raw_arg(&mut std::process::Command::new("explorer.exe"), format!("/select,\"{}\"", path.display())).spawn();
                    }
                    Some(Err(e)) => {
                        log::warn!("gravação falhou: {e}");
                        a.cmd_popup(tr("A gravação falhou").into_owned(), tr(&e).into_owned());
                    }
                    None => {}
                }
                LRESULT(0)
            }
            m if m == crate::deskgroups::WM_APP_DESK_NEW => {
                let _ = SetTimer(Some(hwnd), TIMER_DESK_NEW, 1500, None);
                LRESULT(0)
            }
            m if m == crate::netmon::WM_APP_NET => {
                let text = vitral_core::i18n::tr(crate::netmon::describe(wp.0 as i32)).into_owned();
                let extra = if lp.0 == 1 { vitral_core::i18n::tr("Conexão tarifada (dados móveis)").into_owned() } else { String::new() };
                log::info!("internet: {text}");
                a.cmd_popup(text, extra);
                LRESULT(0)
            }
            m if m == crate::eyedropper::WM_APP_EYEDROPPER => {
                if lp.0 >= 0 {
                    let (hex, rgb) = crate::eyedropper::describe(lp.0 as u32);
                    crate::textedit::copy(hwnd, &hex);
                    a.cmd_popup(format!("{} {hex}", vitral_core::i18n::tr("Cor copiada:")), rgb);
                }
                LRESULT(0)
            }            m if m == crate::deskclick::WM_APP_DESK_DBLCLICK => {
                let (x, y) = ((lp.0 as u64 & 0xffff_ffff) as u32 as i32, ((lp.0 as u64) >> 32) as u32 as i32);
                // Só em espaço vazio: confere se não caiu em cima de um ícone.
                let (cw, ch) = crate::deskicons::spacing();
                let p = crate::deskicons::to_icon_space(RECT { left: x, top: y, right: x, bottom: y });
                let on_icon = crate::deskicons::list().iter().any(|i| p.left >= i.pos.x && p.left < i.pos.x + cw && p.top >= i.pos.y && p.top < i.pos.y + ch);
                if !on_icon || !crate::deskicons::icons_visible() {
                    crate::deskicons::set_icons_visible(!crate::deskicons::icons_visible());
                }
                LRESULT(0)
            }
            WM_CLIPBOARDUPDATE => {
                a.on_clipboard();
                LRESULT(0)
            }
            m if m == crate::googlebar::WM_APP_GOOGLE => {
                // Escondida pelo X: espera um instante (se o app estiver saindo, não reabre).
                let ms = if wp.0 as u32 == EVENT_OBJECT_HIDE { 500 } else { 150 };
                let _ = SetTimer(Some(hwnd), TIMER_GOOGLE, ms, None);
                LRESULT(0)
            }
            m if m == crate::toasts::WM_APP_TOAST => {
                a.on_toast(wp, lp);
                LRESULT(0)
            }
            m if m == crate::prod::WM_APP_PROD => {
                if let Some(b) = &mut a.topbar {
                    b.dirty = true;
                    b.on_panel_data();
                }
                a.sync_desktop_info();
                LRESULT(0)
            }
            m if m == crate::aitext::WM_APP_AI_TEXT => {
                a.ai_text_done();
                LRESULT(0)
            }
            m if m == crate::shellitems::WM_APP_TRASH => {
                if wp.0 == 1 {
                    if let Some(b) = &mut a.topbar {
                        b.dirty = true;
                    }
                } else {
                    crate::shellitems::changed();
                }
                LRESULT(0)
            }
            m if m == topbar::WM_APP_PANEL_DATA => {
                if let Some(b) = &mut a.topbar {
                    b.on_panel_data();
                }
                LRESULT(0)
            }
            m if m == WM_APP_NETWORK => {
                if let (Some(b), Some(n)) = (&mut a.topbar, &a.net) {
                    b.net = n.state();
                    b.dirty = true;
                    b.on_panel_data();
                }
                LRESULT(0)
            }
            m if m != 0 && m == a.msg_taskbar_created => {
                a.on_taskbar_created();
                LRESULT(0)
            }
            m if m != 0 && m == a.msg_bar_returned => {
                a.on_bar_returned();
                LRESULT(1)
            }
            m if m != 0 && m == a.msg_guard_ready => {
                if wp.0 == std::process::id() as usize && vitral_shell::handoff::guard_running() {
                    a.guard_ready = true;
                    if a.pending_taskbar_hide {
                        log::info!("vigia confirmou passagem de bastão; escondendo a barra de tarefas");
                        a.set_taskbar_hidden(true);
                    }
                    return LRESULT(1);
                }
                LRESULT(0)
            }
            WM_ENDSESSION => {
                // Windows desligando ou saindo da conta: devolve a barra e não conta como falha.
                if wp.0 != 0 {
                    watchdog::detach_window();
                    watchdog::idle();
                    a.pending_taskbar_hide = false;
                    log::info!("o Windows está encerrando a sessão");
                    vitral_core::settings::flush();
                    crate::stickies::close_all();
                    a.night.off();
                    if a.taskbar_hidden {
                        a.unhook_tray();
                        vitral_shell::taskbar::restore();
                    }
                    if a.opts.demo.is_none() && a.opts.quit_after.is_none() {
                        started_ok();
                    }
                    log::logger().flush();
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                watchdog::detach_window();
                watchdog::idle();
                crate::stickies::close_all();
                crate::reading::stop();
                crate::recorder::shutdown();
                crate::deskgroups::stop_rules();
                if crate::deskgroups::editing() {
                    crate::deskgroups::finish_edit();
                }
                crate::vgroups::hide_all();
                crate::expander::stop();
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Traz a janela escolhida no Alt+Tab para a frente. O Windows só deixa quem recebeu a última
/// tecla trocar a janela da frente; se recusar, um Alt rápido (com uma tecla neutra no meio,
/// para não abrir menus) libera a troca.
fn switch_to(h: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        if SetForegroundWindow(h).as_bool() {
            return;
        }
        let k = |vk: VIRTUAL_KEY, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, dwExtraInfo: crate::keyhook::MARK, ..Default::default() } },
        };
        let seq = [k(VK_MENU, false), k(VIRTUAL_KEY(0xE8), false), k(VIRTUAL_KEY(0xE8), true), k(VK_MENU, true)];
        SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
        if !SetForegroundWindow(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
    }
}

/// Energia pelo celular. Desligar e reiniciar esperam 30 s (dá para cancelar pelo celular
/// ou com "shutdown /a"); devolve o aviso para a ilha.
fn phone_power(kind: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    let shutdown = |args: &[&str]| {
        let _ = std::process::Command::new("shutdown.exe").args(args).creation_flags(0x0800_0000).spawn();
    };
    match kind {
        "screen" => {
            // Desliga o monitor (volta ao mexer no mouse ou no teclado).
            unsafe {
                let _ = PostMessageW(Some(HWND_BROADCAST), WM_SYSCOMMAND, WPARAM(SC_MONITORPOWER as usize), LPARAM(2));
            }
            None
        }
        "sleep" => {
            std::thread::spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(600));
                unsafe {
                    let _ = windows::Win32::System::Power::SetSuspendState(0, 0, 0);
                }
            });
            Some(vitral_core::i18n::tr("O computador vai dormir").into_owned())
        }
        "restart" => {
            shutdown(&["/r", "/t", "30"]);
            Some(vitral_core::i18n::tr("O computador vai reiniciar em 30 s (cancele pelo celular)").into_owned())
        }
        "shutdown" => {
            shutdown(&["/s", "/t", "30"]);
            Some(vitral_core::i18n::tr("O computador vai desligar em 30 s (cancele pelo celular)").into_owned())
        }
        "cancel" => {
            shutdown(&["/a"]);
            Some(vitral_core::i18n::tr("Desligamento cancelado").into_owned())
        }
        _ => None,
    }
}

/// A barra do Windows deve ficar escondida? Só com o dock aberto, fora do modo de segurança e
/// sem o atalho de emergência.
fn bar_should_hide(chosen: bool, dock: bool, safe_mode: bool, paused: bool) -> bool {
    chosen && dock && !safe_mode && !paused
}

#[cfg(test)]
mod hotkey_tests {
    use super::*;

    /// Dois atalhos com o mesmo número: um passa a fazer o trabalho do outro.
    #[test]
    fn cada_atalho_tem_o_seu_numero() {
        let single = [
            HK_TOGGLE, HK_QUIT, HK_SEARCH, HK_MIC, HK_GAME_OVERLAY, HK_BROWSER, HK_PREFERENCES, HK_CONVERT, HK_AI, HK_ASSIST, HK_QUICKLOOK,
            HK_CONTROL, HK_OVERVIEW, explorerapp::HK_EXPLORER,
        ];
        let ranges = [(HK_TILE, crate::tiling::KEYS.len() as i32), (HK_DESK, 9), (HK_DOCK, 9), (HK_MEDIA, 5)];
        let mut all: Vec<i32> = single.into_iter().chain(ranges.into_iter().flat_map(|(a, n)| a..a + n)).collect();
        let n = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), n);
    }
}

#[cfg(test)]
mod player_tests {
    use super::audio_matches;

    #[test]
    fn bar_follows_the_choice() {
        use super::bar_should_hide;
        assert!(bar_should_hide(true, true, false, false));
        // Sem dock, no modo de segurança ou depois do atalho de emergência ela aparece.
        assert!(!bar_should_hide(true, false, false, false));
        assert!(!bar_should_hide(true, true, true, false));
        assert!(!bar_should_hide(true, true, false, true));
        assert!(!bar_should_hide(false, true, false, false));
    }

    #[test]
    fn player_audio_is_found_by_exe_or_package() {
        assert!(audio_matches(r"c:\users\x\appdata\roaming\spotify\spotify.exe", "Spotify.exe"));
        assert!(audio_matches(r"c:\program files (x86)\microsoft\edge\application\msedge.exe", "MSEdge"));
        assert!(audio_matches(r"c:\program files\google\chrome\application\chrome.exe", "Chrome"));
        assert!(audio_matches(r"c:\program files\windowsapps\spotifyab.spotifymusic_1.2.3.4_x64__zpdnekdrzrea0\spotify.exe", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"));
        assert!(!audio_matches(r"c:\program files\google\chrome\application\chrome.exe", "Spotify.exe"));
        assert!(!audio_matches(r"c:\windows\explorer.exe", ""));
    }
}
