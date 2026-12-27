//! Barra superior: botão Iniciar, app em uso, áreas de trabalho, bandeja, rede, som,
//! bateria, CPU/memória (opcional), data e hora. Painel de controles e calendário.
//!
//! A barra reserva o espaço no topo da tela (janelas maximizadas param embaixo dela).
//! Só redesenha quando algo muda (o relógio, uma vez por minuto).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_FULLSCREENAPP, ABN_POSCHANGED, APPBARDATA, ShellExecuteW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};

use vitral_core::settings::Settings;
use vitral_glass::capture::Capture;
use vitral_glass::{Quality, ShapeRect};
use vitral_render::Gpu;
use vitral_system::network::{NetKind, NetState};
use vitral_system::radios::Radios;
use vitral_system::stats::CpuMeter;

use crate::draw::{self, Ctx, rect};
use crate::glasswin::{GlassWin, panel_params};
use crate::prod::{self, Prod};
use crate::prodpanel::{self, CalView, FocusView};
use crate::sys;
use crate::textedit::{KeyResult, TextEdit};
use crate::text::{self, glyph};
use crate::tray::{self, Tray};

pub const BAR_H: f32 = 30.0;
pub const WM_APP_BAR_APPBAR: u32 = WM_APP + 42;
/// Dados do painel chegaram (rádios, brilho de monitor externo).
pub const WM_APP_PANEL_DATA: u32 = WM_APP + 43;

/// Raio dos grupos de ícones soltos (meia altura: cápsula).
const PILL_RADIUS: f32 = 13.0;
const TIP_DELAY: Duration = Duration::from_millis(550);


#[derive(Clone, Copy, Debug, PartialEq)]
enum Hit {
    Start,
    /// Bolinha do assistente (quando ligado).
    Assistant,
    /// Casinha: mostra a área de trabalho.
    Desktop,
    /// Lixeira (botão direito: esvaziar e mais).
    Trash,
    /// Painel de Controle (botão direito: atalhos dele).
    Panel,
    /// Engrenagem: Configurações do Vitral.
    Settings,
    /// Energia: desligar, reiniciar, suspender e bloquear.
    PowerMenu,
    /// Nome do programa em uso (só para arrastar e esconder).
    App,
    Lang,
    Desk(usize),
    Tray(usize),
    Net,
    Volume,
    Battery,
    Clock,
    Stats,
    Weather,
    Focus,
    Ai,
    Dev,
    /// Central de controle (todos os ajustes rápidos num painel só).
    Control,
    More,
}

/// Como a barra divide a tela com as janelas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarMode {
    /// As janelas maximizadas param embaixo dela.
    Reserve,
    /// Fica por cima das janelas.
    Over,
    /// Some sozinha; encostar o mouse no topo mostra.
    Hide,
}

impl BarMode {
    pub const ALL: [BarMode; 3] = [BarMode::Reserve, BarMode::Over, BarMode::Hide];
    pub const KEY: &'static str = "barra_modo";

    pub fn from_setting(v: Option<&str>) -> Self {
        Self::ALL.into_iter().find(|m| Some(m.key()) == v).unwrap_or(BarMode::Reserve)
    }

    pub fn key(self) -> &'static str {
        match self {
            BarMode::Reserve => "reservar",
            BarMode::Over => "sobrepor",
            BarMode::Hide => "ocultar",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            BarMode::Reserve => "Reservar espaço",
            BarMode::Over => "Por cima das janelas",
            BarMode::Hide => "Ocultar sozinha",
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }
}

/// Um item da barra que dá para esconder (e, quase todos, arrastar para outro lugar).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Desktop,
    Settings,
    Panel,
    Trash,
    Search,
    Assistant,
    Power,
    App,
    Desks,
    Focus,
    Net,
    Control,
    Volume,
    Battery,
    Lang,
}

/// Ordem de fábrica, da esquerda para a direita.
const LEFT_ITEMS: [Item; 9] = [Item::Desktop, Item::Settings, Item::Panel, Item::Trash, Item::Search, Item::Assistant, Item::Power, Item::App, Item::Desks];
const RIGHT_ITEMS: [Item; 5] = [Item::Net, Item::Control, Item::Volume, Item::Battery, Item::Lang];

impl Item {
    /// Os que têm uma chave própria de mostrar/esconder (o assistente tem a opção dele).
    pub const TOGGLES: [Item; 14] = [
        Item::Desktop, Item::Settings, Item::Panel, Item::Trash, Item::Search, Item::Power, Item::App, Item::Desks, Item::Focus, Item::Net, Item::Control, Item::Volume, Item::Battery, Item::Lang,
    ];
    pub const HIDDEN: &'static str = "barra_ocultos";
    pub const ORDER: &'static str = "barra_ordem";

    pub fn key(self) -> &'static str {
        match self {
            Item::Desktop => "area",
            Item::Settings => "config",
            Item::Panel => "painel",
            Item::Trash => "lixeira",
            Item::Search => "busca",
            Item::Assistant => "assistente",
            Item::Power => "energia",
            Item::App => "app",
            Item::Desks => "areas",
            Item::Focus => "foco",
            Item::Net => "rede",
            Item::Control => "central",
            Item::Volume => "som",
            Item::Battery => "bateria",
            Item::Lang => "teclado",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Item::Desktop => "Área de trabalho",
            Item::Settings => "Configurações do VitralNT",
            Item::Panel => "Painel de Controle do Windows",
            Item::Trash => "Lixeira",
            Item::Search => "Busca rápida",
            Item::Assistant => "Assistente",
            Item::Power => "Botão de energia",
            Item::App => "Nome do programa em uso",
            Item::Desks => "Números das áreas de trabalho",
            Item::Focus => "Foco e produtividade",
            Item::Net => "Rede",
            Item::Control => "Central de controle",
            Item::Volume => "Volume",
            Item::Battery => "Bateria",
            Item::Lang => "Idioma do teclado",
        }
    }

    /// Os itens escondidos pela pessoa.
    pub fn hidden(settings: &Settings) -> Vec<Item> {
        let v = list_setting(settings, Item::HIDDEN);
        Item::TOGGLES.into_iter().filter(|i| v.iter().any(|k| k == i.key())).collect()
    }

    /// Mostra ou esconde um item (grava depois quem chamou).
    pub fn toggle(self, settings: &mut Settings) {
        let mut v = Item::hidden(settings);
        match v.iter().position(|i| *i == self) {
            Some(i) => drop(v.remove(i)),
            None => v.push(self),
        }
        settings.set(Item::HIDDEN, &v.iter().map(|i| i.key()).collect::<Vec<_>>().join(","));
    }

    /// Um lado da barra na ordem escolhida; o que não estiver na lista (item novo) vai para o fim.
    fn ordered(saved: &[String], side: &[Item]) -> Vec<Item> {
        let mut out: Vec<Item> = Vec::new();
        for i in saved.iter().filter_map(|k| side.iter().copied().find(|i| i.key() == k)).chain(side.iter().copied()) {
            if !out.contains(&i) {
                out.push(i);
            }
        }
        out
    }
}

/// Põe `item` antes de `before` (ou depois do último visível, se não houver).
fn move_item(list: &mut Vec<Item>, item: Item, before: Option<Item>, last: Option<Item>) {
    let Some(from) = list.iter().position(|i| *i == item) else { return };
    list.remove(from);
    let at = match before {
        Some(b) => list.iter().position(|i| *i == b),
        None => last.and_then(|l| list.iter().position(|i| *i == l)).map(|i| i + 1),
    };
    list.insert(at.unwrap_or(from).min(list.len()), item);
}

impl Hit {
    fn has_tip(self) -> bool {
        matches!(self, Hit::Tray(_) | Hit::Desktop | Hit::Trash | Hit::Panel | Hit::Settings | Hit::Control | Hit::PowerMenu | Hit::Start | Hit::Assistant)
    }

    fn item(self) -> Option<Item> {
        Some(match self {
            Hit::Desktop => Item::Desktop,
            Hit::Settings => Item::Settings,
            Hit::Panel => Item::Panel,
            Hit::Trash => Item::Trash,
            Hit::Start => Item::Search,
            Hit::Assistant => Item::Assistant,
            Hit::PowerMenu => Item::Power,
            Hit::App => Item::App,
            Hit::Desk(_) => Item::Desks,
            Hit::Focus => Item::Focus,
            Hit::Net => Item::Net,
            Hit::Control => Item::Control,
            Hit::Volume => Item::Volume,
            Hit::Battery => Item::Battery,
            Hit::Lang => Item::Lang,
            _ => return None,
        })
    }
}

/// Item sendo arrastado pela barra.
#[derive(Clone, Copy)]
struct Drag {
    item: Item,
    hit: Hit,
    from: f32,
    moved: bool,
}

/// Quanto a barra espera, sem o mouse, antes de sumir; e quanto o mouse espera no topo.
const HIDE_AFTER: Duration = Duration::from_millis(800);
const EDGE_DWELL: Duration = Duration::from_millis(140);

/// O que a barra pediu para a ilha fazer.
pub enum Request {
    None,
    TurnOff,
    /// O Pomodoro mudou (a ilha mostra o tempo).
    Pomodoro,
    /// Os lembretes mudaram (reprogramar o aviso).
    Reminders,
    /// Abrir o menu Iniciar do Vitral.
    Start,
    /// O atalho da busca mudou (registrar de novo).
    SearchKey,
    /// Esvaziar a prateleira de arquivos.
    ClearShelf,
    /// Alt+Tab do Vitral ou atalhos de janelas ligados/desligados.
    WindowKeys,
    /// Ligar/desligar "sempre abrir este app neste lugar" para esta janela.
    RuleToggle(HWND),
    /// Apagar todas as regras de janela.
    ClearRules,
    /// Tecla do microfone, modo jogo ou faixa de FPS mudaram.
    GameKeys,
    /// Abrir o navegador rápido.
    Browser,
    /// Ligar o celular e mostrar o QR Code.
    Phone,
    Preferences,
    /// Abrir (ou trazer para a frente) o assistente.
    Assistant,
    /// O microfone foi mudo/ligado pelo painel.
    MicMuted(bool),
    TrayOverflow(HWND, u32, Option<windows_core::GUID>, tray::Button, POINT),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PanelKind {
    /// Rede: Wi-Fi, Bluetooth, Projetar, modo avião, ponto de acesso, VPN.
    Net,
    /// Som: volume, saídas e volume por programa.
    Sound,
    /// Energia: bateria e brilho.
    Power,
    Ai,
    Dev,
    Calendar,
    /// Pomodoro, tarefas, notas e lembretes.
    Focus,
    /// Só o clima: agora, hoje e os próximos dias.
    Weather,
    /// Central de controle: rádios, volume, brilho, bateria, saída de som e atalhos.
    Control,
}

#[derive(Default)]
struct PanelData {
    radios: Option<Radios>,
    /// O Windows recusou ligar/desligar o Bluetooth (privacidade dos rádios).
    bt_denied: bool,
    /// Abrir as configurações de Bluetooth (na thread da interface).
    open_bt_settings: bool,
    /// Brilho do monitor externo (DDC/CI), se ele aceitar.
    ext_brightness: Option<u32>,
    /// Redes por perto e aparelhos pareados (lidos só ao abrir a lista).
    wifi: Option<vitral_system::wlan::Listing>,
    devices: Option<Vec<vitral_system::btdevices::BtDevice>>,
    /// Rede ou aparelho conectando agora.
    busy: Option<String>,
    /// Resultado da última conexão, se algo deu errado.
    note: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum PHit {
    /// Conectar o Claude (ligar a consulta ou abrir o Claude Code para renovar o login).
    AiConnect(u8),
    Wifi,
    Bluetooth,
    Mute,
    Volume,
    Brightness,
    Networks,
    BtSettings,
    Settings,
    Power,
    Cast,
    Airplane,
    Hotspot,
    Vpn,
    PowerSettings,
    PrevMonth,
    NextMonth,
    /// Calendário ampliado (mês + próximos 14 dias) ou normal.
    CalWide,
    Today,
    Day(i64),
    AgendaSetup,
    SetupSave,
    SetupCancel,
    WeatherToggle,
    /// Cidade e liga/desliga do clima (no painel do clima).
    WeatherSetup,
    Tab(u8),
    PomoStart,
    PomoSkip,
    PomoStop,
    /// Ajuste do Pomodoro (qual linha, mais?).
    Adj(u8, bool),
    /// Caixa de texto.
    Field(u8),
    TaskAdd,
    TaskCycle(u64),
    TaskDel(u64),
    TaskRow(u64),
    NoteNew,
    NoteOpen(u64),
    NoteBack,
    NoteDel,
    RemAdd,
    RemDel(u64),
    RemRow(u64),
    /// Alterna a repetição (não repete → todo dia → dias úteis → toda semana).
    RemRepeat(u64),
    DevOpen(u16),
    DevCopy(u16),
    DevStop(u32),
    /// Saída de som (índice na lista).
    Output(u8),
    /// Volume de um programa.
    AppVol(u8),
    /// Mudo de um programa.
    AppMute(u8),
    /// Entrada de som (microfone) na lista.
    Input(u8),
    /// Perfil de áudio (clique aplica ou guarda; botão direito guarda por cima).
    Profile(u8),
    /// Volta o som a como estava ao abrir o painel.
    AudioRestore,
    SoundSettings,
    Mixer,
    /// Fixar na barra / ocultar um limite das IAs (índice na lista mostrada).
    AiPin(u8),
    AiHide(u8),
    AiUnhide,
    /// Abre as Configurações do Windows (central de controle).
    WinSettings,
    /// Volume e mudo do microfone.
    MicVol,
    MicMute,
    /// Listas dentro do painel: aparelhos Bluetooth, voltar e procurar de novo.
    Devices,
    ListBack,
    ListRefresh,
    /// Uma rede da lista, e conectar/desconectar a escolhida.
    NetRow(u8),
    NetGo,
    /// Conectar/desconectar um aparelho da lista.
    DeviceGo(u8),
    /// Lista de redes do próprio Windows.
    WinNetworks,
    /// Permissão de Localização do Windows (Wi-Fi no Windows 11).
    Location,
}

/// Abas do painel de rede e da central: a lista de redes e a de aparelhos.
const TAB_NETWORKS: u8 = 1;
const TAB_DEVICES: u8 = 2;
/// Linhas visíveis nessas listas (a rodinha mostra o resto).
const LIST_ROWS: usize = 7;

struct Panel {
    /// Item escolhido pelo teclado (setas/Tab andam, Enter/Espaço apertam).
    kfocus: Option<PHit>,
    kind: PanelKind,
    win: GlassWin,
    mouse: Option<(f32, f32)>,
    month: i32,
    drag: Option<PHit>,
    hits: Vec<(PHit, D2D_RECT_F)>,
    data: Arc<Mutex<PanelData>>,
    opened: Instant,
    dirty: bool,
    /// Aba do painel de Foco.
    tab: u8,
    edits: Vec<TextEdit>,
    focus_edit: Option<usize>,
    note_open: Option<u64>,
    hint: Option<String>,
    scroll: f32,
    content_h: f32,
    /// Dia escolhido no calendário (dias desde 1970).
    day: Option<i64>,
    /// Calendário mostrando a configuração de agenda e clima.
    setup: bool,
    /// Metade de um caractere (emoji) que chegou em dois WM_CHAR.
    surrogate: Option<u16>,
    /// Segundos do Pomodoro mostrados no painel.
    shown_secs: Option<u64>,
    /// Saídas de som e volume por programa (painel de controle).
    audio: AudioView,
    /// Limites das IAs na ordem mostrada (para Fixar/Ocultar).
    ai_keys: Vec<String>,
    /// Rede escolhida na lista (o nome em bytes).
    pick: Option<Vec<u8>>,
}

/// O que o painel de controle mostra do som: saídas e programas.
#[derive(Default)]
struct AudioView {
    /// Volume e mudo do microfone padrão.
    mic: Option<(f32, bool)>,
    outputs: Vec<vitral_system::audio::Output>,
    inputs: Vec<vitral_system::audio::Output>,
    apps: Vec<(vitral_system::audio::AppVolume, String)>,
    profiles: Vec<Option<crate::audioprof::Snap>>,
    /// Como o som estava antes da primeira mudança feita neste painel ("Restaurar").
    before: Option<crate::audioprof::Snap>,
    loaded: Option<Instant>,
}

/// Altura do cartão do microfone.
const MIC_H: f32 = 44.0;
/// Máximo de programas mostrados no volume por app.
const MAX_APPS: usize = 6;

impl AudioView {
    fn load() -> Self {
        let outputs = vitral_system::audio::outputs();
        let apps = vitral_system::audio::app_volumes()
            .into_iter()
            .take(MAX_APPS)
            .map(|a| {
                let name = if a.key.is_empty() {
                    "Sons do sistema".to_string()
                } else {
                    crate::apps::file_description(&a.exe).unwrap_or_else(|| {
                        let f = a.exe.rsplit(['\\', '/']).next().unwrap_or(&a.exe);
                        f.strip_suffix(".exe").or_else(|| f.strip_suffix(".EXE")).unwrap_or(f).to_string()
                    })
                };
                (a, name)
            })
            .collect();
        Self { mic: vitral_system::mic::level(), outputs, inputs: vitral_system::audio::inputs(), apps, profiles: crate::audioprof::load(), before: None, loaded: Some(Instant::now()) }
    }

    /// Guarda como o som está, uma vez, antes de mexer.
    fn remember(&mut self, volume: Option<&vitral_system::volume::VolumeWatcher>) {
        if self.before.is_none() {
            self.before = Some(crate::audioprof::Snap::now(volume.and_then(|v| v.get())));
        }
    }

    /// Altura extra que o som ocupa no painel de controle.
    fn extra_h(&self) -> f32 {
        let o = if self.outputs.is_empty() { 0.0 } else { 18.0 + 28.0 * self.outputs.len() as f32 + 6.0 };
        let a = if self.apps.is_empty() { 0.0 } else { 18.0 + 30.0 * self.apps.len() as f32 + 4.0 };
        let i = if self.inputs.is_empty() { 0.0 } else { 18.0 + 28.0 * self.inputs.len() as f32 + 6.0 };
        // Perfis (18 + 30 + 8); os atalhos (40) cabem na sobra que o painel já tinha.
        let m = if self.mic.is_some() { MIC_H + 10.0 } else { 0.0 };
        o + a + i + m + 56.0 + 4.0
    }
}

struct Tip {
    /// Mantém a janela da dica aberta enquanto existir.
    _win: GlassWin,
    text: String,
}

pub struct TopBar {
    overflow: Vec<Hit>,
    pub hwnd: HWND,
    /// Atalho que a busca rápida conseguiu (para marcar no menu).
    pub search_key: &'static str,
    /// Apps com regra de janela (para marcar no menu).
    pub rule_keys: Vec<String>,
    /// Nome de cada área de trabalho (vazio = sem nome).
    desk_names: Vec<String>,
    /// A área mudou: texto para a ilha.
    desk_note: Option<String>,
    pub hmon: HMONITOR,
    win: GlassWin,
    pub scale: f32,
    mode: BarMode,
    /// Escondida (modo "ocultar sozinha"), esperando o mouse no topo.
    tucked: bool,
    /// Fim da animação de sumir: aí a janela vira só a primeira linha da tela.
    tuck_done: Option<Instant>,
    idle_since: Option<Instant>,
    edge_since: Option<Instant>,
    /// Itens escondidos e a ordem de cada lado.
    hidden: Vec<Item>,
    left: Vec<Item>,
    right: Vec<Item>,
    drag: Option<Drag>,
    /// A dica deste item já foi pedida (um item sem texto não fica redesenhando a barra).
    tip_tried: bool,
    /// Versão nova publicada (a engrenagem ganha um pontinho e o menu, um atalho).
    pub new_version: Option<String>,
    appbar: bool,
    in_appbar: bool,
    last_reserve_fix: Option<Instant>,
    /// Quantas vezes seguidas o pedido de espaço não adiantou.
    reserve_fails: u32,
    pub dirty: bool,
    fullscreen: bool,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    /// Botão apertado agora (fica um pouco mais claro enquanto o mouse está pressionado).
    pressed: Option<Hit>,
    /// Relógio mostrado no último quadro e a troca animada (texto antigo, quando trocou).
    last_clock: String,
    clock_anim: Option<(String, Instant)>,
    hover_since: Option<(Hit, Instant)>,
    hits: Vec<(Hit, D2D_RECT_F)>,
    app_name: String,
    /// Idioma do teclado do app em primeiro plano e o próximo layout (só com 2+ layouts).
    lang: Option<(String, isize)>,
    lang_hwnd: HWND,
    desks: Option<(usize, usize)>,
    pub net: NetState,
    pub battery: Option<(bool, u8)>,
    /// Pequenas animações dos ícones (lixeira, Wi-Fi, bateria): o que foi visto por último
    /// e quando cada uma começou. Só rodam por um instante depois de uma mudança.
    icon_seen: IconSeen,
    icon_anim: [Option<(Instant, u8)>; 4],
    pub volume: Option<(f32, bool)>,
    /// Brilho da tela do notebook (o Windows avisa quando muda).
    pub brightness: Option<u32>,
    stats_on: bool,
    /// Mostrar a bolinha do assistente ao lado da lupa.
    assistant_on: bool,
    /// Calendário ampliado, e onde ele abre (o relógio).
    cal_wide: bool,
    cal_anchor: D2D_RECT_F,
    reopen_cal: bool,
    /// Uso das IAs (Codex, Claude, Gemini): lido num thread à parte a cada minuto.
    ai_on: bool,
    ai: Arc<Mutex<Vec<vitral_productivity::aiusage::Usage>>>,
    /// Apps de cada IA neste PC (nome curto, o que abrir), achados uma vez fora da interface.
    ai_apps: Arc<Mutex<Option<Vec<(&'static str, String)>>>>,
    /// Ícones desses apps (carregados uma vez).
    ai_icons: Option<Vec<(&'static str, windows::Win32::Graphics::Direct2D::ID2D1Bitmap1)>>,
    ai_at: Option<Instant>,
    /// Consultar o uso do Claude no servidor da Anthropic (usa a internet; desligado por padrão).
    ai_claude: bool,
    /// Consultar o uso do Gemini/Antigravity (pelo Antigravity CLI, usa a internet).
    ai_gemini: bool,
    /// Consultar o uso do ChatGPT na hora (pelo Codex CLI, usa a internet).
    ai_chatgpt: bool,
    /// Avisos já dados: (limite, quando renova, tipo).
    ai_alerted: std::collections::HashSet<(String, i64, u8)>,
    /// A primeira leitura só marca o que já vale (avisa só quando algo muda depois).
    ai_primed: bool,
    /// Quantos limites mostrar na barra (os mais urgentes; os fixados sempre aparecem).
    ai_count: usize,
    /// Limites fixados na barra e ocultos (chaves como "codex.sessao").
    ai_pinned: Vec<String>,
    ai_hidden: Vec<String>,
    /// Servidores de desenvolvimento abertos (porta, programa), lidos num thread à parte.
    dev: Arc<Mutex<Vec<vitral_system::devports::DevServer>>>,
    dev_at: Option<Instant>,
    dev_busy: Arc<std::sync::atomic::AtomicBool>,
    cpu: CpuMeter,
    cpu_pct: Option<f32>,
    mem_pct: Option<u32>,
    netm: vitral_system::stats::NetMeter,
    /// Velocidade da rede já escrita ("↓ 1,2 MB/s  ↑ 40 KB/s").
    net_speed: Option<String>,
    minute: u16,
    panel: Option<Panel>,
    tip: Option<Tip>,
    prints: bool,
    notify: HWND,
    pub frames: u64,
    weather_on: bool,
    /// Sem cidade: mostra o convite no lugar da temperatura.
    weather_invite: bool,
    /// Indicador dos servidores de desenvolvimento (localhost). Desligado por padrão.
    dev_on: bool,
    /// Informações (IAs, foco, clima, CPU) do lado esquerdo da barra.
    info_left: bool,
    dwrite: windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    /// Minutos do Pomodoro mostrados na barra.
    pomo_shown: Option<u64>,
    /// Ícones soltos em grupos de vidro (sem a faixa inteira).
    floating: bool,
    /// Grupos desenhados no último quadro (DIP).
    pills: Vec<D2D_RECT_F>,
}

fn now_local() -> windows::Win32::Foundation::SYSTEMTIME {
    unsafe { GetLocalTime() }
}

fn days_in_month(y: i32, m: i32) -> i32 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Dia da semana (0 = domingo).
fn weekday(y: i32, m: i32, d: i32) -> i32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d).rem_euclid(7)
}

fn open_uri(uri: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(uri), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

impl TopBar {
    pub fn apply_preferences(&mut self, settings: &Settings) {
        let floating = settings.get_bool("barra_flutuante", true);
        if self.floating != floating {
            self.floating = floating;
            self.win.params.corner_radius = if floating { PILL_RADIUS } else { 0.0 };
            self.pills.clear();
        }
        self.set_mode(BarMode::from_setting(settings.get(BarMode::KEY)));
        self.read_items(settings);
        self.stats_on = settings.get_bool("barra_cpu_memoria", false);
        self.assistant_on = crate::assistant::Mode::from_setting(settings.get(crate::assistant::KEY)) != crate::assistant::Mode::Off;
        let ai = settings.get_bool("uso_ias", true);
        if self.ai_on != ai {
            self.ai_on = ai;
            if ai {
                self.ai_at = None;
                self.refresh_ai();
            }
        }
        self.mark_bg_dirty();
        self.dirty = true;
    }

    /// O microfone foi mudo/ligado por fora do painel (tecla ou ilha).
    pub fn mic_changed(&mut self, muted: bool) {
        if let Some(p) = &mut self.panel
            && let Some(m) = &mut p.audio.mic
        {
            m.1 = muted;
            p.dirty = true;
        }
    }

    fn read_items(&mut self, settings: &Settings) {
        let order = list_setting(settings, Item::ORDER);
        self.hidden = Item::hidden(settings);
        self.left = Item::ordered(&order, &LEFT_ITEMS);
        self.right = Item::ordered(&order, &RIGHT_ITEMS);
        self.dirty = true;
    }

    fn save_order(&self, settings: &mut Settings) {
        let v: Vec<String> = self.left.iter().chain(&self.right).map(|i| i.key().to_string()).collect();
        save_list(settings, Item::ORDER, &v);
    }

    fn set_mode(&mut self, mode: BarMode) {
        if self.mode == mode {
            return;
        }
        log::info!("barra superior: {}", mode.key());
        self.mode = mode;
        self.untuck();
        // Escondendo sozinha, a barra inteira segura o mouse (senão sumiria entre os grupos).
        self.win.set_whole(mode == BarMode::Hide);
        self.reserve_fails = 0;
        self.last_reserve_fix = None;
        self.update_appbar();
    }

    /// Some (o compositor anima) e fica só com a primeira linha da tela, à espera do mouse.
    fn tuck(&mut self, now: Instant) {
        self.tucked = true;
        self.tip = None;
        self.idle_since = None;
        self.edge_since = None;
        self.hover_since = None;
        self.tuck_done = Some(now + self.win.vanish());
    }

    fn untuck(&mut self) {
        self.idle_since = None;
        self.edge_since = None;
        self.tuck_done = None;
        if std::mem::take(&mut self.tucked) {
            self.win.reappear();
            self.dirty = true;
        }
    }

    /// Demonstração: some agora e, 3 s depois, age como se o mouse encostasse no topo.
    pub fn demo_edge(&mut self) {
        self.set_mode(BarMode::Hide);
        self.tuck(Instant::now());
        self.edge_since = Some(Instant::now() + Duration::from_secs(3));
    }

    /// Esconder sozinha: decide se some ou volta. Devolve quando conferir de novo e se a barra
    /// está à vista.
    fn auto_hide(&mut self, now: Instant) -> (Option<Instant>, bool) {
        if self.mode != BarMode::Hide {
            return (None, true);
        }
        if self.tucked {
            if self.panel.is_some() || self.edge_since.is_some_and(|t| now >= t + EDGE_DWELL) {
                self.untuck();
                return (None, true);
            }
            if self.tuck_done.is_some_and(|t| now >= t) {
                self.tuck_done = None;
                self.win.keep_strip(1);
            }
            let wake = [self.tuck_done, self.edge_since.map(|t| t + EDGE_DWELL)].into_iter().flatten().min();
            return (wake, false);
        }
        if self.mouse.is_some() || self.panel.is_some() || self.drag.is_some() {
            self.idle_since = None;
            return (None, true);
        }
        let hide_at = *self.idle_since.get_or_insert(now) + HIDE_AFTER;
        if now >= hide_at {
            self.tuck(now);
            return (self.tuck_done, false);
        }
        (Some(hide_at), true)
    }

    pub fn create(gpu: &Gpu, hmon: HMONITOR, settings: &Settings, prints: bool, notify: HWND) -> windows_core::Result<Self> {
        let m = sys::monitor_info(hmon).rcMonitor;
        let scale = sys::monitor_scale(hmon);
        let h = (BAR_H * scale).round() as i32;
        let r = RECT { left: m.left, top: m.top, right: m.right, bottom: m.top + h };
        let floating = settings.get_bool("barra_flutuante", true);
        let mut params = panel_params(if floating { PILL_RADIUS } else { 0.0 });
        params.tint = [0.04, 0.045, 0.06, 0.42];
        params.edge_width = 6.0;
        params.refraction = 6.0;
        let mut win = GlassWin::new(gpu, r, scale, false, prints, params)?;
        win.kind = crate::appearance::Surface::Bar;
        let mut b = Self {
            overflow: Vec::new(),
            hwnd: win.hwnd,
            hmon,
            win,
            scale,
            mode: BarMode::from_setting(settings.get(BarMode::KEY)),
            tucked: false,
            tuck_done: None,
            idle_since: None,
            edge_since: None,
            hidden: Vec::new(),
            left: Vec::new(),
            right: Vec::new(),
            drag: None,
            tip_tried: false,
            new_version: None,
            appbar: false,
            in_appbar: false,
            last_reserve_fix: None,
            reserve_fails: 0,
            dirty: true,
            fullscreen: false,
            mouse: None,
            tracking: false,
            pressed: None,
            last_clock: String::new(),
            clock_anim: None,
            hover_since: None,
            hits: Vec::new(),
            app_name: String::new(),
            lang: None,
            lang_hwnd: HWND::default(),
            desks: None,
            rule_keys: Vec::new(),
            desk_names: Vec::new(),
            desk_note: None,
            net: NetState::default(),
            battery: None,
            icon_seen: IconSeen::default(),
            icon_anim: [None; 4],
            volume: None,
            brightness: None,
            stats_on: settings.get_bool("barra_cpu_memoria", false),
            assistant_on: crate::assistant::Mode::from_setting(settings.get(crate::assistant::KEY)) != crate::assistant::Mode::Off,
            cal_wide: settings.get_bool("calendario_amplo", false),
            cal_anchor: D2D_RECT_F::default(),
            reopen_cal: false,
            ai_on: settings.get_bool("uso_ias", true),
            ai: Arc::new(Mutex::new(Vec::new())),
            ai_apps: Arc::new(Mutex::new(None)),
            ai_icons: None,
            ai_at: None,
            ai_claude: settings.get_bool("uso_claude_online", false),
            ai_gemini: settings.get_bool("uso_gemini_online", false),
            ai_chatgpt: settings.get_bool("uso_chatgpt_online", false),
            search_key: "",
            ai_alerted: std::collections::HashSet::new(),
            ai_primed: false,
            ai_count: settings.get("ias_barra").and_then(|v| v.parse().ok()).unwrap_or(2usize).clamp(1, 5),
            ai_pinned: ai_keys_setting(settings, "ias_fixadas"),
            ai_hidden: ai_keys_setting(settings, "ias_ocultas"),
            dev: Arc::new(Mutex::new(Vec::new())),
            dev_at: None,
            dev_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cpu: CpuMeter::default(),
            cpu_pct: None,
            mem_pct: None,
            netm: Default::default(),
            net_speed: None,
            minute: u16::MAX,
            panel: None,
            tip: None,
            prints,
            notify,
            frames: 0,
            weather_on: settings.get_bool("clima", true),
            weather_invite: false,
            dev_on: settings.get_bool("barra_servidores", false),
            info_left: settings.get_bool("barra_info_esquerda", true),
            floating,
            pills: Vec::new(),
            dwrite: gpu.dwrite.clone(),
            pomo_shown: None,
        };
        b.read_items(settings);
        b.win.set_whole(b.mode == BarMode::Hide);
        b.update_appbar();
        b.win.show(false);
        b.on_foreground();
        log::info!("barra superior pronta ({} px)", r.right - r.left);
        Ok(b)
    }

    pub fn destroy(&mut self) {
        drop(self.panel.take());
        crate::app::schedule_trim();
        self.tip = None;
        if self.appbar {
            {
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
                crate::tray::appbar_msg(ABM_REMOVE, &mut abd);
            }
            self.appbar = false;
        }
    }

    /// Reserva o topo da tela (como a barra do Windows faz embaixo).
    fn update_appbar(&mut self) {
        // O Explorer pode avisar no meio da própria chamada: não entra de novo.
        if self.in_appbar {
            return;
        }
        self.in_appbar = true;
        self.update_appbar_now();
        self.in_appbar = false;
    }

    fn update_appbar_now(&mut self) {
        // Em tela cheia a barra só se esconde e continua com o espaço reservado (como a
        // barra do Windows): soltar e pedir de novo deixava, às vezes, o topo sem reserva.
        // Nos outros dois modos ela não reserva nada.
        let want = self.mode == BarMode::Reserve;
        {
            let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
            if want && !self.appbar {
                abd.uCallbackMessage = WM_APP_BAR_APPBAR;
                crate::tray::appbar_msg(ABM_NEW, &mut abd);
                self.appbar = true;
            }
            if !want {
                if self.appbar {
                    crate::tray::appbar_msg(ABM_REMOVE, &mut abd);
                    self.appbar = false;
                }
                return;
            }
            let m = sys::monitor_info(self.hmon).rcMonitor;
            let h = (BAR_H * self.scale).round() as i32;
            abd.uEdge = ABE_TOP;
            abd.rc = RECT { left: m.left, top: m.top, right: m.right, bottom: m.top + h };
            crate::tray::appbar_msg(ABM_QUERYPOS, &mut abd);
            abd.rc.bottom = abd.rc.top + h;
            crate::tray::appbar_msg(ABM_SETPOS, &mut abd);
        }
    }

    /// Confere se o Windows ainda guarda o espaço da barra; se esqueceu, pede de novo
    /// (senão as janelas maximizadas ficam por baixo da barra). Devolve `true` quando pedir de
    /// novo já falhou 3 vezes: aí só uma barra nova (outra janela) resolve.
    pub fn check_reserved(&mut self) -> bool {
        if self.fullscreen || self.in_appbar || self.mode != BarMode::Reserve {
            return false;
        }
        let wait = if self.reserve_fails > 3 { 60 } else { 10 };
        if self.last_reserve_fix.is_some_and(|t| t.elapsed() < Duration::from_secs(wait)) {
            return false;
        }
        let mi = sys::monitor_info(self.hmon);
        let h = (BAR_H * self.scale).round() as i32;
        if mi.rcWork.top >= mi.rcMonitor.top + h {
            self.reserve_fails = 0;
            return false;
        }
        self.last_reserve_fix = Some(Instant::now());
        self.reserve_fails += 1;
        if self.reserve_fails > 3 && self.panel.is_none() {
            return true;
        }
        log::warn!("o Windows perdeu o espaço reservado da barra superior: pedindo de novo ({}ª vez)", self.reserve_fails);
        if self.appbar {
            {
                let mut abd = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: self.hwnd, ..Default::default() };
                crate::tray::appbar_msg(ABM_REMOVE, &mut abd);
            }
            self.appbar = false;
        }
        self.update_appbar();
        false
    }

    /// O PC acordou: confere o espaço reservado já, sem o descanso entre um pedido e outro.
    pub fn check_reserved_soon(&mut self) {
        self.last_reserve_fix = None;
        self.reserve_fails = 0;
        self.dirty = true;
    }

    /// O Explorer reiniciou: o lugar reservado precisa ser pedido de novo.
    pub fn place_appbar_again(&mut self) {
        self.appbar = false;
        self.update_appbar();
        self.dirty = true;
    }

    pub fn place(&mut self, gpu: &Gpu) {
        let m = sys::monitor_info(self.hmon).rcMonitor;
        let scale = sys::monitor_scale(self.hmon);
        let _ = self.win.set_scale(gpu, scale);
        self.scale = scale;
        let h = (BAR_H * scale).round() as i32;
        let _ = self.win.move_to(gpu, RECT { left: m.left, top: m.top, right: m.right, bottom: m.top + h });
        if self.tucked && self.tuck_done.is_none() {
            self.win.keep_strip(1);
        }
        self.update_appbar();
        self.dirty = true;
    }

    /// Retângulos de tela que a captura precisa vigiar (barra e painel).
    pub fn regions(&self, out: &mut Vec<RECT>) {
        if !self.fullscreen && !self.tucked {
            out.push(self.win.rect);
        }
        if let Some(p) = &self.panel {
            out.push(p.win.rect);
        }
    }

    pub fn set_fullscreen(&mut self, fs: bool) {
        if fs == self.fullscreen {
            return;
        }
        self.fullscreen = fs;
        drop(self.panel.take());
        crate::app::schedule_trim();
        self.tip = None;
        unsafe {
            let _ = ShowWindow(self.hwnd, if fs { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
        self.update_appbar();
        self.dirty = true;
    }

    pub fn raise(&self) {
        if self.fullscreen || self.panel.is_some() {
            return;
        }
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER);
        }
    }

    pub fn mark_bg_dirty(&mut self) {
        self.win.bg_dirty = true;
        if let Some(p) = &mut self.panel {
            p.win.bg_dirty = true;
        }
    }

    /// A janela em primeiro plano mudou: nome do app e área de trabalho.
    pub fn on_foreground(&mut self) {
        let fg = unsafe { GetForegroundWindow() };
        let mut name = String::new();
        if !fg.is_invalid() && crate::apps::is_app_window(fg, std::process::id()) {
            let w = crate::apps::describe(fg);
            name = crate::apps::AppRef::from_window(&w).name;
        }
        if name.is_empty() {
            name = "Área de trabalho".into();
        }
        if name != self.app_name {
            self.app_name = name;
            self.dirty = true;
        }
        if !fg.is_invalid() && crate::apps::is_app_window(fg, std::process::id()) {
            self.lang_hwnd = fg;
        }
        self.refresh_lang();
        self.check_desks();
    }

    /// Idioma do teclado do app em primeiro plano (o layout muda sem trocar de janela).
    fn refresh_lang(&mut self) {
        let l = crate::sys::keyboard_lang(self.lang_hwnd);
        if l.as_ref().map(|x| &x.0) != self.lang.as_ref().map(|x| &x.0) {
            self.dirty = true;
        }
        self.lang = l;
    }

    pub fn check_desks(&mut self) {
        let d = vitral_shell::vdesk::state();
        // Nome trocado na Visão de Tarefas (sem trocar de área): só redesenha.
        if d.is_some() && d == self.desks {
            let names = vitral_shell::vdesk::names();
            if names != self.desk_names {
                self.desk_names = names;
                self.dirty = true;
            }
        }
        if d != self.desks {
            let changed = matches!((self.desks, d), (Some((_, a)), Some((_, b))) if a != b);
            self.desks = d;
            self.desk_names = if d.is_some() { vitral_shell::vdesk::names() } else { Vec::new() };
            if let (true, Some((_, cur))) = (changed, d) {
                let name = self.desk_names.get(cur).cloned().unwrap_or_default();
                self.desk_note = Some(if name.is_empty() { format!("Área {}", cur + 1) } else { format!("{} · {name}", cur + 1) });
            }
            self.dirty = true;
        }
    }

    pub fn take_desk_change(&mut self) -> Option<String> {
        self.desk_note.take()
    }

    /// A cada 2 s: CPU e memória (se ligados).
    pub fn tick(&mut self) {
        if !self.fullscreen {
            self.refresh_lang();
        }
        if self.stats_on && !self.fullscreen {
            let c = self.cpu.sample();
            let m = vitral_system::stats::memory_percent();
            let rc = c.map(|v| v.round());
            if rc != self.cpu_pct.map(|v| v.round()) || m != self.mem_pct {
                self.cpu_pct = c;
                self.mem_pct = m;
                self.dirty = true;
            }
            use vitral_system::stats::format_speed;
            let n = self.netm.sample().map(|(d, u)| format!("↓ {}   ↑ {}", format_speed(d), format_speed(u)));
            if n.is_some() && n != self.net_speed {
                self.net_speed = n;
                self.dirty = true;
            }
        }
        if self.panel.as_ref().is_some_and(|p| matches!(p.kind, PanelKind::Calendar | PanelKind::Weather)) {
            // Virou o dia com o calendário aberto.
            if let Some(p) = &mut self.panel {
                p.dirty = true;
            }
        }
    }

    /// Os limites que vão para a barra: fixados primeiro, depois os mais urgentes.
    /// As IAs que vão para a barra (fixadas primeiro, depois as mais urgentes), cada uma com os
    /// limites dela: (nome curto, [(marca "5h"/"sem", uso %)]).
    fn ai_chips(&self) -> Vec<(&'static str, Vec<(String, f32)>)> {
        let now = unix_now();
        let list = self.ai.lock().unwrap();
        let mut g: Vec<_> = vitral_productivity::aiusage::groups(&list, now).into_iter().filter(|g| !self.ai_hidden.contains(&g.key)).collect();
        g.sort_by_key(|x| self.ai_pinned.iter().position(|k| *k == x.key).unwrap_or(usize::MAX));
        let pinned = g.iter().filter(|x| self.ai_pinned.contains(&x.key)).count();
        g.truncate(self.ai_count.max(pinned));
        g.iter()
            .map(|x| {
                // Uma parte por janela (5 h, semana): no Antigravity, o maior entre os modelos.
                let mut parts: Vec<(String, f32)> = Vec::new();
                for m in &x.metrics {
                    let tag = vitral_core::i18n::tr(&format!("ia:{}", m.tag)).trim_start_matches("ia:").to_string();
                    match parts.iter_mut().find(|p| p.0 == tag) {
                        Some(p) => p.1 = p.1.max(m.used(now)),
                        None => parts.push((tag, m.used(now))),
                    }
                }
                (x.short, parts)
            })
            .collect()
    }

    /// A saída de som mudou: o painel relê saídas e programas.
    pub fn audio_changed(&mut self) {
        if let Some(p) = &mut self.panel {
            p.audio.loaded = None;
        }
        self.on_panel_data();
    }

    pub fn on_panel_data(&mut self) {
        if let Some(p) = &mut self.panel {
            p.dirty = true;
            if std::mem::take(&mut p.data.lock().unwrap().open_bt_settings) {
                open_uri("ms-settings:bluetooth");
            }
        }
        self.dirty = true;
    }

    /// Avisos para a ilha, uma vez por limite e por janela: sobram 30% e 10%, vai acabar antes
    /// de renovar no ritmo atual, e a semana vai renovar quase sem uso.
    pub fn take_ai_alerts(&mut self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        if !self.ai_on {
            return out;
        }
        let now = unix_now();
        let list = self.ai.lock().unwrap().clone();
        let metrics = vitral_productivity::aiusage::metrics(&list, now);
        if metrics.is_empty() {
            return out;
        }
        for m in metrics {
            if self.ai_hidden.iter().any(|h| h == vitral_productivity::aiusage::group_key(&m.key)) || now >= m.win.resets_at {
                continue;
            }
            let left = m.left(now);
            let label = if m.tag == "5h" { "da sessão" } else { "da semana" };
            let seen = &mut self.ai_alerted;
            let mut once = |kind: u8, text: String, out: &mut Vec<(String, String)>| {
                if seen.insert((m.key.clone(), m.win.resets_at, kind)) {
                    out.push((m.short.to_string(), text));
                }
            };
            if left <= 10.0 {
                once(10, format!("sobram só {left:.0}% {label}"), &mut out);
                // Já avisou do pior: o aviso dos 30% não vem depois.
                once(30, String::new(), &mut Vec::new());
            } else if left <= 30.0 {
                once(30, format!("sobram {left:.0}% {label}"), &mut out);
            }
            if let Some(t) = m.pace(now).and_then(|p| p.runs_out_at)
                && t > now
                && t < m.win.resets_at
            {
                once(1, format!("no ritmo atual, o limite {label} acaba em {} (antes de renovar)", ai_in(t - now)), &mut out);
            }
            // Semana renovando em menos de 1 dia com mais da metade sobrando.
            if m.tag == "sem" && m.win.resets_at - now < 86_400 && left > 50.0 {
                once(2, format!("a semana renova em {} e ainda sobram {left:.0}%", ai_in(m.win.resets_at - now)), &mut out);
            }
        }
        if !self.ai_primed {
            self.ai_primed = true;
            out.clear();
        }
        out
    }

    /// Relê as portas dos servidores de desenvolvimento (a cada 10 s; 2 s com o painel aberto).
    pub fn refresh_dev(&mut self) {
        if !self.dev_on {
            return;
        }
        let open = self.panel.as_ref().is_some_and(|p| p.kind == PanelKind::Dev);
        let every = if open { 2 } else { 10 };
        if self.dev_at.is_some_and(|t| t.elapsed().as_secs() < every) {
            return;
        }
        if self.dev_busy.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        self.dev_at = Some(Instant::now());
        let (dev, busy) = (self.dev.clone(), self.dev_busy.clone());
        let notify = self.notify.0 as isize;
        let _ = std::thread::Builder::new().name("portas-dev".into()).stack_size(128 * 1024).spawn(move || {
            let v = vitral_system::devports::list();
            let changed = {
                let mut g = dev.lock().unwrap();
                let c = *g != v;
                *g = v;
                c
            };
            busy.store(false, std::sync::atomic::Ordering::Release);
            if changed {
                unsafe {
                    let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PANEL_DATA, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    pub fn refresh_ai(&mut self) {
        if !self.ai_on {
            return;
        }
        let open = self.panel.as_ref().is_some_and(|p| p.kind == PanelKind::Ai);
        let every = if open { 10 } else { 60 };
        if self.ai_at.is_some_and(|t| t.elapsed().as_secs() < every) {
            return;
        }
        self.ai_at = Some(Instant::now());
        let ai = self.ai.clone();
        let ai_apps = self.ai_apps.clone();
        let notify = self.notify.0 as isize;
        let claude = self.ai_claude;
        let gemini = self.ai_gemini;
        let chatgpt = self.ai_chatgpt;
        let _ = std::thread::Builder::new().name("uso-ias".into()).stack_size(256 * 1024).spawn(move || {
            let v = vitral_productivity::aiusage::read_all(claude, gemini, chatgpt);
            // Primeira vez: acha o app de cada IA (para o ícone).
            let found_apps = ai_apps.lock().unwrap().is_none() && {
                let list = find_ai_apps();
                *ai_apps.lock().unwrap() = Some(list);
                true
            };
            // Guarda os números sempre (antes, na primeira leitura, a busca dos ícones pulava isso
            // e a barra ficava só com "IAs" até a leitura seguinte).
            let new_data = {
                let mut g = ai.lock().unwrap();
                let c = *g != v;
                *g = v;
                c
            };
            let changed = found_apps || new_data;
            if changed {
                unsafe {
                    let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PANEL_DATA, WPARAM(0), LPARAM(0));
                }
            }
        });
    }

    /// Quando acordar para redesenhar (None = só quando chegar mensagem).
    pub fn next_wake(&mut self, now: Instant, capture_min: Duration, live: bool, prod: Option<&Prod>) -> Option<Instant> {
        if self.fullscreen {
            return None;
        }
        let (hide_wake, visible) = self.auto_hide(now);
        if !visible {
            return hide_wake;
        }
        let t = now_local();
        if t.wMinute != self.minute {
            self.dirty = true;
        }
        // Pomodoro: a barra mostra os minutos; o painel aberto, os segundos.
        let pomo_left = prod.and_then(|p| if p.pomo.is_running() { p.pomo.left(now) } else { None });
        let shown = prod.and_then(|p| p.pomo.left(now)).map(|l| (l.as_millis() as u64).div_ceil(60_000));
        if shown != self.pomo_shown {
            self.dirty = true;
        }
        if let (Some(p), Some(l)) = (self.panel.as_mut(), pomo_left) {
            if p.kind == PanelKind::Focus && p.tab == 0 {
                let secs = (l.as_millis() as u64).div_ceil(1000);
                if Some(secs) != p.shown_secs {
                    p.dirty = true;
                }
            }
        }
        if let Some((h, since)) = self.hover_since {
            if h.has_tip() && !self.tip_tried && now.duration_since(since) >= TIP_DELAY {
                self.tip_tried = true;
                self.dirty = true;
            }
        }
        if self.clock_anim.as_ref().is_some_and(|(_, t)| now.duration_since(*t).as_secs_f32() < CLOCK_ROLL + 0.05) {
            self.dirty = true;
        }
        if self.icon_anim.iter().flatten().any(|(t, _)| now.duration_since(*t).as_millis() < 1300) {
            self.dirty = true;
        }
        if crate::musictint::busy() {
            self.music_tint_changed();
        }
        if crate::hoverfx::busy() {
            // Realce do mouse acendendo/apagando.
            self.dirty = true;
            if let Some(p) = self.panel.as_mut() {
                p.dirty = true;
            }
        }
        if self.dirty || self.panel.as_ref().is_some_and(|p| p.dirty) {
            return Some(now);
        }
        // Próximo minuto.
        let secs = 60 - t.wSecond as u64;
        let mut wake = now + Duration::from_millis(secs * 1000 - t.wMilliseconds as u64 + 5);
        if let Some(t) = hide_wake {
            wake = wake.min(t);
        }
        if let Some((h, since)) = self.hover_since {
            if h.has_tip() && !self.tip_tried {
                wake = wake.min(since + TIP_DELAY);
            }
        }
        if let Some(l) = pomo_left {
            let ms = l.as_millis() as u64;
            let to_min = match ms % 60_000 { 0 => 60_000, r => r };
            wake = wake.min(now + Duration::from_millis(to_min + 3));
            if self.panel.as_ref().is_some_and(|p| p.kind == PanelKind::Focus && p.tab == 0) {
                let to_sec = match ms % 1000 { 0 => 1000, r => r };
                wake = wake.min(now + Duration::from_millis(to_sec + 2));
            }
        }
        if live && (self.win.bg_dirty || self.panel.as_ref().is_some_and(|p| p.win.bg_dirty)) {
            let t = self.win.last_bg + capture_min;
            if now >= t {
                self.dirty = true;
                return Some(now);
            }
            wake = wake.min(t);
        }
        Some(wake)
    }

    pub fn waitable(&self) -> HANDLE {
        self.win.waitable()
    }

    // ---------- desenho ----------

    /// Carrega os ícones das IAs (uma vez, depois que os apps foram achados).
    fn ensure_ai_icons(&mut self, gpu: &Gpu) {
        if self.ai_icons.is_some() {
            return;
        }
        let Some(list) = self.ai_apps.lock().unwrap().clone() else { return };
        let px = (32.0 * self.scale).round() as u32;
        let icons: Vec<_> = list
            .into_iter()
            .filter_map(|(short, launch)| crate::apps::load_icon(gpu, &crate::apps::AppRef::from_launch(&launch), px).map(|b| (short, b)))
            .collect();
        log::info!("barra: ícones das IAs: {}", icons.iter().map(|i| i.0).collect::<Vec<_>>().join(", "));
        self.ai_icons = Some(icons);
    }

    pub fn frame(&mut self, gpu: &Gpu, capture: Option<&Capture>, quality: Quality, mut tray: Option<&mut Tray>, prod: Option<&Prod>) -> windows_core::Result<()> {
        if std::mem::take(&mut self.reopen_cal) {
            let _ = self.open_panel(gpu, PanelKind::Calendar, self.cal_anchor);
        }
        if self.tucked {
            // Escondida: nada a desenhar até o mouse voltar.
            return Ok(());
        }
        let now = Instant::now();
        if self.ai_on {
            self.ensure_ai_icons(gpu);
        }
        let ai_icons = self.ai_icons.clone().unwrap_or_default();
        let t = now_local();
        self.minute = t.wMinute;
        if let Some(tr) = tray.as_deref_mut() {
            tr.update_bitmaps(gpu);
        }
        // Dados para o desenho (cópias baratas).
        let icons: Vec<(usize, Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>)> =
            tray.as_deref().map(|tr| tr.visible().map(|(i, ic)| (i, ic.bmp.clone())).collect()).unwrap_or_default();
        let (w, h) = self.win.size_px();
        let s = self.scale;
        let shapes: Vec<ShapeRect> = if self.floating {
            self.pills.iter().map(|r| ShapeRect { x: r.left * s, y: r.top * s, w: (r.right - r.left) * s, h: (r.bottom - r.top) * s }).collect()
        } else {
            vec![ShapeRect { x: 0.0, y: 0.0, w, h }]
        };
        let cursor = self.mouse.map(|(x, y)| (x * s, y * s));
        let hover = self.mouse.and_then(|(x, y)| self.hits.iter().find(|(_, r)| inside(r, x, y)).map(|(h, _)| *h));
        let dragging = self.drag.filter(|d| d.moved).map(|d| d.hit);
        let pressed = dragging.or(self.pressed.filter(|p| hover == Some(*p)));
        let mut hits: Vec<(Hit, D2D_RECT_F)> = Vec::new();
        let dw = self.dwrite.clone();
        // Largura real de um texto (DIP), para os grupos não sobrarem vazios.
        let measure = |fmt: &windows::Win32::Graphics::DirectWrite::IDWriteTextFormat, t: &str| -> f32 {
            let u: Vec<u16> = vitral_core::i18n::tr(t).encode_utf16().collect();
            unsafe {
                dw.CreateTextLayout(&u, fmt, 4000.0, 100.0)
                    .and_then(|l| {
                        let mut m = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                        l.GetMetrics(&mut m).map(|_| m.widthIncludingTrailingWhitespace / s)
                    })
                    .unwrap_or(200.0)
            }
        };
        let width = w / s;
        let (left_edge, right_edge) = bar_edges(width);
        let shown = |i: &Item| !self.hidden.contains(i) && (*i != Item::Assistant || self.assistant_on);
        let left: Vec<Item> = self.left.iter().copied().filter(shown).collect();
        let right_side: Vec<Item> = self.right.iter().copied().filter(shown).collect();
        let focus_on = shown(&Item::Focus);
        let has_update = self.new_version.is_some();
        let icons_w = 32.0 * left.iter().filter(|i| !matches!(i, Item::App | Item::Desks)).count() as f32;
        let name_w = (measure(&self.win.fonts.title, &self.app_name) + 8.0).min(220.0).min((left_edge - icons_w - 20.0).max(0.0));
        let clock = if width >= 1050.0 {
            format!("{}  {:02}:{:02}", vitral_core::i18n::short_date(t.wDayOfWeek as usize, t.wDay as u32, t.wMonth as u32), t.wHour, t.wMinute)
        } else {
            format!("{:02}:{:02}", t.wHour, t.wMinute)
        };
        let clock_w = measure(&self.win.fonts.body_right, &clock) + 18.0;
        // Minuto novo: só a parte que mudou desliza (a antiga sobe e some, a nova sobe de baixo).
        if !self.last_clock.is_empty() && self.last_clock != clock && !crate::appearance::reduced_motion() {
            self.clock_anim = Some((std::mem::take(&mut self.last_clock), now));
        }
        self.last_clock = clock.clone();
        let clock_roll: Option<(String, String, String, f32, f32)> = self.clock_anim.as_ref().and_then(|(old, t)| {
            let p = now.duration_since(*t).as_secs_f32() / CLOCK_ROLL;
            if p >= 1.0 {
                return None;
            }
            // Parte comum no começo (data, hora que não mudou) fica parada.
            let k = old.chars().zip(clock.chars()).take_while(|(a, b)| a == b).count();
            let prefix: String = clock.chars().take(k).collect();
            let new_tail: String = clock.chars().skip(k).collect();
            let old_tail: String = old.chars().skip(k).collect();
            let w_new = measure(&self.win.fonts.body_right, &new_tail);
            Some((prefix, old_tail, new_tail, w_new, p))
        });
        if clock_roll.is_none() {
            self.clock_anim = None;
        }
        let mut overflow = Vec::new();
        // Uma ficha por IA: ícone (ou o nome) e os limites lado a lado: "5h 0%  sem 16%".
        let ai_chips: Vec<AiChipView> = if self.ai_on {
            self.ai_chips()
                .into_iter()
                .map(|(short, parts)| {
                    let icon = ai_icons.iter().find(|i| i.0 == short).map(|i| i.1.clone());
                    let lead = if icon.is_some() { 26.0 } else { measure(&self.win.fonts.body, short) + 14.0 };
                    let parts: Vec<(String, String, f32, f32, f32)> = parts
                        .into_iter()
                        .map(|(tag, used)| {
                            let pct = format!("{used:.0}%");
                            let (tw, pw) = (measure(&self.win.fonts.small, &tag), measure(&self.win.fonts.body, &pct));
                            (tag, pct, used, tw, pw)
                        })
                        .collect();
                    let w = lead + parts.iter().map(|p| p.3 + 3.0 + p.4).sum::<f32>() + 9.0 * (parts.len().saturating_sub(1)) as f32 + 8.0;
                    AiChipView { short, icon, lead, parts, w }
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut name_rect = rect(0.0, 0.0, 0.0, 0.0);
        let floating = self.floating;
        let app_name = self.app_name.clone();
        let lang = self.lang.clone();
        let desks = self.desks;
        // A área atual mostra o nome (se tiver); as outras, só o número.
        let desk_w: Vec<(String, f32)> = match desks {
            Some((n, cur)) => (0..n.min(9))
                .map(|i| {
                    let name = self.desk_names.get(i).filter(|s| i == cur && !s.is_empty());
                    let label = match name {
                        Some(nm) => format!("{} {}", i + 1, nm.chars().take(18).collect::<String>()),
                        None => (i + 1).to_string(),
                    };
                    let w = if name.is_some() { measure(&self.win.fonts.button, &label) + 16.0 } else { 22.0 };
                    (label, w)
                })
                .collect(),
            None => Vec::new(),
        };
        let net = self.net.clone();
        let battery = self.battery;
        // Animações curtas dos ícones quando algo muda (nada roda parado).
        let seen = IconSeen {
            started: true,
            trash: crate::shellitems::trash_count(),
            online: net.kind != NetKind::None && net.internet,
            charging: battery.is_some_and(|(c, _)| c),
        };
        if self.icon_seen.started && seen != self.icon_seen && !crate::appearance::reduced_motion() {
            if seen.trash > self.icon_seen.trash {
                self.icon_anim[ANIM_TRASH] = Some((now, TRASH_IN));
            } else if seen.trash == 0 && self.icon_seen.trash > 0 {
                self.icon_anim[ANIM_TRASH] = Some((now, TRASH_EMPTY));
            }
            if seen.online && !self.icon_seen.online {
                self.icon_anim[ANIM_NET] = Some((now, 0));
            }
            if seen.charging && !self.icon_seen.charging {
                self.icon_anim[ANIM_BATTERY] = Some((now, 0));
            }
        }
        self.icon_seen = seen;
        let anim_p = |i: usize| -> Option<(f32, u8)> {
            self.icon_anim[i].and_then(|(t, k)| {
                let p = now.duration_since(t).as_secs_f32() * 1000.0 / ANIM_MS[i];
                (p < 1.0).then_some((p, k))
            })
        };
        let (trash_anim, net_anim, bat_anim, vol_anim) = (anim_p(ANIM_TRASH), anim_p(ANIM_NET), anim_p(ANIM_BATTERY), anim_p(ANIM_VOL));
        let trash_full = crate::shellitems::trash_full(self.hwnd);
        let volume = self.volume;
        let stats = self.stats_on.then_some((self.cpu_pct, self.mem_pct, self.net_speed.clone()));
        let weather = if self.weather_on {
            prod.and_then(|p| p.shared.lock().unwrap().weather.as_ref().map(|w| (w.temp, w.code, w.is_day)))
        } else {
            None
        };
        // Clima ligado e sem cidade: um convite no lugar da temperatura.
        let invite = self.weather_on && weather.is_none() && prod.is_some_and(|p| p.shared.lock().unwrap().need_city);
        self.weather_invite = invite;
        let invite_w = if invite { (measure(&self.win.fonts.body, &vitral_core::i18n::tr("Clima")) + 38.0).ceil() } else { 0.0 };
        let pomo = prod.and_then(|p| p.pomo.left(now).map(|l| (l, p.pomo.phase, p.pomo.is_running())));

        let dev_n = if self.dev_on { self.dev.lock().unwrap().len() } else { 0 };
        self.pomo_shown = pomo.map(|(l, _, _)| (l.as_millis() as u64).div_ceil(60_000));
        let bh = BAR_H;
        let info_left = self.info_left;
        // CPU, memória e rede: texto e largura (arredondada para não mudar a cada número).
        let stats_txt = stats.map(|(cpu, mem, speed)| {
            let mut t = format!("CPU {:>2.0}%   RAM {}%", cpu.unwrap_or(0.0), mem.unwrap_or(0));
            if let Some(sp) = &speed {
                t.push_str("   ");
                t.push_str(sp);
            }
            t
        });
        let stats_w = stats_txt.as_ref().map(|t| ((measure(&self.win.fonts.small, t) + 14.0) / 20.0).ceil() * 20.0).unwrap_or(0.0);
        // Informações, da esquerda para a direita, na ordem do lado em que ficam.
        let mut info: Vec<Info> = Vec::new();
        let ai: Vec<Info> = if !self.ai_on {
            Vec::new()
        } else if ai_chips.is_empty() {
            vec![Info::AiLabel]
        } else {
            (0..ai_chips.len()).map(Info::AiChip).collect()
        };
        if info_left {
            info.extend(ai);
            if stats_txt.is_some() {
                info.push(Info::Stats);
            }
            if focus_on {
                info.push(Info::Focus);
            }
            if dev_n > 0 {
                info.push(Info::Dev);
            }
        } else {
            if stats_txt.is_some() {
                info.push(Info::Stats);
            }
            info.extend(ai);
            if dev_n > 0 {
                info.push(Info::Dev);
            }
            if focus_on {
                info.push(Info::Focus);
            }
        }
        let info_w = |it: &Info| -> f32 {
            match it {
                Info::Weather if invite => invite_w,
                Info::Weather => 58.0,
                Info::Focus => if pomo.is_some() { 80.0 } else { 30.0 },
                Info::Dev => 52.0,
                Info::AiLabel => 40.0,
                Info::AiChip(i) => ai_chips[*i].w,
                Info::Stats => stats_w,
            }
        };
        self.win.draw_many(gpu, capture, quality, &shapes, cursor, |c| {
            let cy = bh * 0.5;
            let hl = |c: &Ctx, r: D2D_RECT_F, id: Hit| {
                {
                    let a = crate::hoverfx::mix(&r, hover == Some(id), 0.0, 0.13) + if pressed == Some(id) { 0.09 } else { 0.0 };
                    if a > 0.002 {
                        c.white(a);
                        c.fill_round(sr(c, r), c.s(6.0));
                    }
                }
            };
            // Ícone "vivo": cresce um pouco com o mouse em cima e afunda ao apertar (molinha
            // suave pelo realce), com `extra` para pulinhos próprios (volume, lixeira).
            let pop = |c: &Ctx, r: D2D_RECT_F, id: Hit, extra: f32, f: &dyn Fn()| {
                let hv = crate::hoverfx::peek(&r);
                let pr = crate::hoverfx::level(&rect(r.left, r.top + 4000.0, r.right - r.left, r.bottom - r.top), pressed == Some(id));
                // Itens largos (bateria) mexem menos: o mesmo movimento em pixels.
                let size = (30.0 / (r.right - r.left).max(1.0)).min(1.0);
                let k = if crate::appearance::reduced_motion() { 1.0 } else { 1.0 + (0.09 * hv - 0.12 * pr) * size + extra };
                draw::with_spin(c, sr(c, r), k, 0.0, || f());
            };
            // Glifo com uma sombra bem macia embaixo: destaca sobre o vidro claro e dá volume.
            let icon = |c: &Ctx, fmt: &windows::Win32::Graphics::DirectWrite::IDWriteTextFormat, g: &str, r: D2D_RECT_F, a: f32| {
                let dark = crate::appearance::light();
                if dark {
                    c.color(1.0, 1.0, 1.0, 0.35 * a);
                } else {
                    c.color(0.0, 0.0, 0.0, 0.28 * a);
                }
                text::draw(c.d2d, fmt, c.brush, g, sr(c, rect(r.left, r.top + 0.8, r.right - r.left, r.bottom - r.top)));
                c.white(a);
                text::draw(c.d2d, fmt, c.brush, g, sr(c, r));
            };
            let draw_info = |c: &Ctx, it: Info, r: D2D_RECT_F| {
                hl(c, r, it.hit());
                match it {
                    Info::Weather => {
                        if let Some((temp, code, day)) = weather {
                            prodpanel::draw_sky(c, r.left + 14.0, cy, 17.0, vitral_productivity::weather::sky(code), day);
                            c.white(0.92);
                            text::draw(c.d2d, &c.fonts.body, c.brush, &format!("{temp:.0}°"), sr(c, rect(r.left + 27.0, 0.0, r.right - r.left - 27.0, bh)));
                        } else if invite {
                            prodpanel::draw_sky(c, r.left + 15.0, cy, 17.0, vitral_productivity::weather::sky(2), true);
                            c.white(0.8);
                            text::draw(c.d2d, &c.fonts.body, c.brush, "Clima", sr(c, rect(r.left + 29.0, 0.0, r.right - r.left - 29.0, bh)));
                        }
                    }
                    Info::Focus => match pomo {
                        Some((left, phase, running)) => {
                            let col = if phase == vitral_productivity::pomodoro::Phase::Focus { draw::TIMER_COLOR } else { prodpanel::GREEN };
                            c.color(col.0, col.1, col.2, if running { 1.0 } else { 0.55 });
                            text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::TIMER, sr(c, rect(r.left + 2.0, 0.0, 26.0, bh)));
                            c.white(if running { 0.95 } else { 0.6 });
                            let mins = (left.as_millis() as u64).div_ceil(60_000);
                            text::draw(c.d2d, &c.fonts.body, c.brush, &format!("{mins} min"), sr(c, rect(r.left + 28.0, 0.0, r.right - r.left - 28.0, bh)));
                        }
                        None => {
                            c.white(0.88);
                            text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::TASKS, sr(c, r));
                        }
                    },
                    Info::Dev => {
                        c.color(0.36, 0.82, 0.52, 1.0);
                        c.fill_round(sr(c, rect(r.left + 7.0, cy - 3.0, 6.0, 6.0)), c.s(3.0));
                        c.white(0.92);
                        text::draw(c.d2d, &c.fonts.body, c.brush, &format!("</> {dev_n}"), sr(c, rect(r.left + 17.0, 0.0, r.right - r.left - 17.0, bh)));
                    }
                    Info::AiLabel => {
                        c.white(0.94);
                        text::draw(c.d2d, &c.fonts.body_center, c.brush, "IAs", sr(c, r));
                    }
                    Info::AiChip(i) => {
                        let chip = &ai_chips[i];
                        match &chip.icon {
                            Some(b) => unsafe {
                                c.d2d.DrawBitmap(b, Some(&sr(c, rect(r.left + 6.0, cy - 8.0, 16.0, 16.0))), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                            },
                            None => {
                                c.white(0.92);
                                text::draw(c.d2d, &c.fonts.body, c.brush, chip.short, sr(c, rect(r.left + 7.0, 0.0, chip.lead, bh)));
                            }
                        }
                        // Cada limite: a marca apagada e o número na cor do uso.
                        let mut px = r.left + chip.lead;
                        for (k, (tag, pct, used, tw, pw)) in chip.parts.iter().enumerate() {
                            if k > 0 {
                                c.white(0.25);
                                c.fill_round(sr(c, rect(px + 3.0, cy - 6.0, 1.0, 12.0)), 0.0);
                                px += 9.0;
                            }
                            c.white(0.6);
                            text::draw(c.d2d, &c.fonts.small, c.brush, tag, sr(c, rect(px, 0.0, tw + 2.0, bh)));
                            px += tw + 3.0;
                            let col = ai_color(*used);
                            c.color(col.0, col.1, col.2, 1.0);
                            text::draw(c.d2d, &c.fonts.body, c.brush, pct, sr(c, rect(px, 0.0, pw + 2.0, bh)));
                            px += pw;
                        }
                    }
                    Info::Stats => {
                        if let Some(t) = &stats_txt {
                            c.white(0.8);
                            text::draw(c.d2d, &c.fonts.small, c.brush, t, sr(c, rect(r.left + 6.0, 0.0, r.right - r.left - 6.0, bh)));
                        }
                    }
                }
            };
            // --- esquerda ---
            let mut x = 8.0;
            for item in &left {
                match item {
                    // Casinha: vai direto para a área de trabalho (clique de novo para voltar às janelas).
                    Item::Desktop => {
                        let r = rect(x, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Desktop);
                        pop(c, r, Hit::Desktop, 0.0, &|| icon(c, &c.fonts.icon, "\u{E80F}", rect(x, 0.0, 30.0, bh), 0.92));
                        hits.push((Hit::Desktop, r));
                        x += 32.0;
                    }
                    // Engrenagem: as Configurações do Vitral.
                    Item::Settings => {
                        let r = rect(x, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Settings);
                        // A engrenagem gira um pouquinho com o mouse em cima.
                        {
                            let hv = crate::hoverfx::peek(&r);
                            let pr = crate::hoverfx::level(&rect(r.left, r.top + 4000.0, r.right - r.left, r.bottom - r.top), pressed == Some(Hit::Settings));
                            let k = if crate::appearance::reduced_motion() { 1.0 } else { 1.0 + 0.06 * hv - 0.12 * pr };
                            let rot = if crate::appearance::reduced_motion() { 0.0 } else { 60.0 * hv };
                            draw::with_spin(c, sr(c, r), k, rot, || icon(c, &c.fonts.icon, "\u{E713}", rect(x, 0.0, 30.0, bh), 0.92));
                        }
                        if has_update {
                            // Há uma versão nova publicada.
                            c.color(0.36, 0.72, 1.0, 1.0);
                            c.fill_round(sr(c, rect(x + 20.0, bh * 0.5 - 9.0, 6.0, 6.0)), c.s(3.0));
                        }
                        hits.push((Hit::Settings, r));
                        x += 32.0;
                    }
                    // Chave inglesa: o Painel de Controle do Windows.
                    Item::Panel => {
                        let r = rect(x, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Panel);
                        pop(c, r, Hit::Panel, 0.0, &|| icon(c, &c.fonts.icon, "\u{E90F}", rect(x, 0.0, 30.0, bh), 0.92));
                        hits.push((Hit::Panel, r));
                        x += 32.0;
                    }
                    // Lixeira: com um pontinho quando tem algo dentro.
                    Item::Trash => {
                        let r = rect(x, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Trash);
                        // Recebeu algo: um papelzinho cai dentro e a lixeira dá um pulinho.
                        // Esvaziou: ela chacoalha.
                        let (mut dx, mut dy) = (0.0f32, 0.0f32);
                        match trash_anim {
                            Some((p, TRASH_IN)) => {
                                if p < 0.55 {
                                    let q = ease_out(p / 0.55);
                                    c.color(0.36, 0.72, 1.0, 1.0 - q * 0.6);
                                    c.fill_round(sr(c, rect(x + 12.0, 1.0 + q * (cy - 5.0), 6.0, 6.0)), c.s(1.5));
                                } else {
                                    let q = (p - 0.55) / 0.45;
                                    dy = -(q * std::f32::consts::PI).sin() * 2.5;
                                }
                            }
                            Some((p, _)) => dx = (p * std::f32::consts::PI * 6.0).sin() * 2.5 * (1.0 - p),
                            None => {}
                        }
                        pop(c, r, Hit::Trash, 0.0, &|| icon(c, &c.fonts.icon, "\u{E74D}", rect(x + dx, dy, 30.0, bh), 0.92));
                        if trash_full {
                            c.color(0.36, 0.72, 1.0, 1.0);
                            c.fill_round(sr(c, rect(x + 19.0 + dx, bh * 0.5 - 8.0 + dy, 5.0, 5.0)), c.s(2.5));
                        }
                        hits.push((Hit::Trash, r));
                        x += 32.0;
                    }
                    // Lupa: o menu Iniciar do Vitral (busca, apps e energia). Botão direito: menu do sistema.
                    Item::Search => {
                        let r = rect(x, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Start);
                        pop(c, r, Hit::Start, 0.0, &|| icon(c, &c.fonts.icon, "\u{E721}", rect(x, 0.0, 30.0, bh), 0.92));
                        hits.push((Hit::Start, r));
                        x += 32.0;
                    }
                    // Energia: desligar, reiniciar, suspender e bloquear.
                    Item::Power => {
                        let r = rect(x, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::PowerMenu);
                        pop(c, r, Hit::PowerMenu, 0.0, &|| icon(c, &c.fonts.icon, "\u{E7E8}", rect(x, 0.0, 30.0, bh), 0.92));
                        hits.push((Hit::PowerMenu, r));
                        x += 32.0;
                    }
                    // Nome do programa em uso.
                    Item::App => {
                        if name_w >= 24.0 {
                            c.white(0.95);
                            x += 4.0;
                            name_rect = rect(x, 3.0, name_w + 4.0, bh - 6.0);
                            text::draw(c.d2d, &c.fonts.title, c.brush, &app_name, sr(c, rect(x + 4.0, 0.0, name_w, bh)));
                            hits.push((Hit::App, name_rect));
                            x += name_w + 8.0;
                        }
                    }
                    // Áreas de trabalho.
                    Item::Desks => {
                        if let Some((_, cur)) = desks {
                            for (i, (label, dw)) in desk_w.iter().enumerate() {
                                let id = Hit::Desk(i);
                                if x + dw + 5.0 > left_edge {
                                    overflow.push(id);
                                    continue;
                                }
                                let r = rect(x, 6.0, *dw, bh - 12.0);
                                if i == cur {
                                    c.white(0.85);
                                    c.fill_round(sr(c, r), c.s(5.0));
                                    // Texto no tom oposto ao da pílula (que segue o tema).
                                    if crate::appearance::light() {
                                        c.color(1.0, 1.0, 1.0, 1.0);
                                    } else {
                                        c.color(0.05, 0.05, 0.07, 1.0);
                                    }
                                } else {
                                    hl(c, r, id);
                                    c.white(0.7);
                                }
                                text::draw(c.d2d, &c.fonts.button, c.brush, label, sr(c, r));
                                hits.push((id, r));
                                x += dw + 4.0;
                            }
                        }
                    }
                    Item::Assistant => {
                        // Assistente: uma bolinha colorida, a mesma da janela dele.
                        let r = rect(x, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Assistant);
                        let (cx, cy) = (x + 15.0, bh * 0.5);
                        c.color(0.62, 0.36, 1.0, 0.9);
                        c.fill_round(sr(c, rect(cx - 6.0, cy - 7.0, 12.0, 12.0)), c.s(6.0));
                        c.accent(0.95);
                        c.fill_round(sr(c, rect(cx - 7.0, cy - 5.0, 12.0, 12.0)), c.s(6.0));
                        c.color(0.2, 0.85, 0.95, 0.7);
                        c.fill_round(sr(c, rect(cx - 2.0, cy - 1.0, 8.0, 8.0)), c.s(4.0));
                        c.color(1.0, 1.0, 1.0, 0.6);
                        c.fill_round(sr(c, rect(cx - 4.5, cy - 4.0, 4.0, 2.6)), c.s(1.3));
                        hits.push((Hit::Assistant, r));
                        x += 32.0;
                    }
                    _ => {}
                }
            }
            x += 4.0;
            // Informações à esquerda (IAs, foco, clima, CPU e memória), num grupo próprio.
            if info_left && !info.is_empty() {
                let mut lx = if floating {
                    x + 14.0
                } else {
                    c.white(0.18);
                    c.fill_round(sr(c, rect(x + 2.0, 9.0, 1.0, bh - 18.0)), 0.0);
                    x + 8.0
                };
                let limit = left_edge - 6.0;
                for it in &info {
                    let iw = info_w(it);
                    if lx + iw > limit {
                        if !overflow.contains(&it.hit()) {
                            overflow.push(it.hit());
                        }
                        continue;
                    }
                    let r = rect(lx, 3.0, iw, bh - 6.0);
                    draw_info(c, *it, r);
                    hits.push((it.hit(), r));
                    lx += iw + 4.0;
                }
                if overflow.contains(&Hit::Ai) && !hits.iter().any(|(h, _)| *h == Hit::Ai) && lx + 40.0 <= limit {
                    let r = rect(lx, 3.0, 40.0, bh - 6.0);
                    draw_info(c, Info::AiLabel, r);
                    hits.push((Hit::Ai, r));
                }
                if hits.iter().any(|(h, _)| *h == Hit::Ai) {
                    overflow.retain(|h| *h != Hit::Ai);
                }
            }
            // --- direita ---
            let right = w / s - 10.0;
            let cw = clock_w;
            let r = rect(right - cw, 3.0, cw, bh - 6.0);
            hl(c, r, Hit::Clock);
            c.white(0.95);
            match &clock_roll {
                None => text::draw(c.d2d, &c.fonts.body_right, c.brush, &clock, sr(c, rect(r.left, 0.0, cw - 8.0, bh))),
                Some((prefix, old_tail, new_tail, w_new, p)) => {
                    let tr = r.left + cw - 8.0;
                    text::draw(c.d2d, &c.fonts.body_right, c.brush, prefix, sr(c, rect(r.left, 0.0, cw - 8.0 - w_new, bh)));
                    let e = ease_out(*p);
                    let clip = sr(c, rect(tr - w_new - 30.0, 4.0, w_new + 34.0, bh - 8.0));
                    unsafe { c.d2d.PushAxisAlignedClip(&clip, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
                    c.white(0.95 * (1.0 - e));
                    text::draw(c.d2d, &c.fonts.body_right, c.brush, old_tail, sr(c, rect(r.left, -10.0 * e, cw - 8.0, bh)));
                    c.white(0.95 * e);
                    text::draw(c.d2d, &c.fonts.body_right, c.brush, new_tail, sr(c, rect(r.left, 10.0 * (1.0 - e), cw - 8.0, bh)));
                    unsafe { c.d2d.PopAxisAlignedClip() };
                }
            }
            hits.push((Hit::Clock, r));
            // Clima colado na data e hora (mesma cápsula).
            let mut wx = right - cw - 2.0;
            if weather.is_some() || invite {
                let ww = info_w(&Info::Weather);
                let r = rect(wx - ww, 3.0, ww, bh - 6.0);
                draw_info(c, Info::Weather, r);
                hits.push((Hit::Weather, r));
                wx -= ww + 2.0;
            }
            // Ícones soltos: um respiro entre os grupos (cada um vira uma cápsula).
            let gap = if floating { 18.0 } else { 0.0 };
            let mut x = wx - 2.0 - gap;
            // A faixa lateral deixa espaço para o menu, mesmo com todos os controles ligados.
            let floor = right_edge + 49.0;
            for item in right_side.iter().rev() {
                match item {
                    Item::Lang => {
                        if let Some((label, _)) = &lang {
                            let lw = if label.len() > 3 { 62.0 } else { 44.0 };
                            if x - lw < floor {
                                overflow.push(Hit::Lang);
                            } else {
                                let r = rect(x - lw, 3.0, lw, bh - 6.0);
                                hl(c, r, Hit::Lang);
                                c.white(0.9);
                                text::draw(c.d2d, &c.fonts.button, c.brush, label, sr(c, r));
                                hits.push((Hit::Lang, r));
                                x -= lw + 2.0;
                            }
                        }
                    }
                    Item::Battery => {
                        if let Some((charging, pct)) = battery {
                            let bw = 78.0;
                            if x - bw < floor {
                                overflow.push(Hit::Battery);
                            } else {
                            let r = rect(x - bw, 3.0, bw, bh - 6.0);
                            hl(c, r, Hit::Battery);
                            let col = if pct <= 20 && !charging { (1.0, 0.36, 0.32) } else if charging { (0.35, 0.85, 0.45) } else { (1.0, 1.0, 1.0) };

                            // Começou a carregar: a carga enche de baixo até o nível atual.
                            let frac = match bat_anim {
                                Some((p, _)) => pct as f32 / 100.0 * ease_out(p).max(0.08),
                                None => pct as f32 / 100.0,
                            };
                            pop(c, r, Hit::Battery, 0.0, &|| {
                                c.white(0.9);
                                text::draw(c.d2d, &c.fonts.body_right, c.brush, &format!("{pct}%"), sr(c, rect(r.left, 0.0, 38.0, bh)));
                                draw::battery_icon(c, c.s(r.left + 44.0), c.s(cy), frac, col, charging);
                            });
                            hits.push((Hit::Battery, r));
                            x -= bw + 2.0;
                            }
                        }
                    }
                    Item::Volume => {
                        if x - 30.0 < floor { overflow.push(Hit::Volume); } else {
                        let r = rect(x - 30.0, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Volume);
                        let g = match volume {
                            Some((_, true)) => glyph::MUTE,
                            Some((v, _)) if v < 0.01 => glyph::VOL0,
                            Some((v, _)) if v < 0.34 => glyph::VOL1,
                            Some((v, _)) if v < 0.67 => glyph::VOL2,
                            _ => glyph::VOL3,
                        };
                        // Volume mudou: pulinho rápido (sobe e assenta).
                        let bump = vol_anim.map_or(0.0, |(p, _)| 0.16 * (p * std::f32::consts::PI).sin() * (1.0 - p * 0.5));
                        pop(c, r, Hit::Volume, bump, &|| icon(c, &c.fonts.icon, g, r, 0.92));
                        hits.push((Hit::Volume, r));
                        x -= 32.0;
                        }
                    }
                    Item::Control => {
                        // Central de controle: duas chavinhas desenhadas (uma ligada, outra desligada).
                        if x - 30.0 < floor { overflow.push(Hit::Control); } else {
                        let r = rect(x - 30.0, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Control);
                        pop(c, r, Hit::Control, 0.0, &|| {
                            let (mx, my) = (r.left + 15.0, cy);
                            for (k, on) in [(0.0f32, true), (1.0, false)] {
                                let ty = my - 5.5 + k * 7.0;
                                c.white(if on { 0.92 } else { 0.5 });
                                c.fill_round(sr(c, rect(mx - 8.0, ty, 16.0, 6.0)), c.s(3.0));
                                let kx = if on { mx + 2.5 } else { mx - 7.5 };
                                if on {
                                    if crate::appearance::light() { c.color(1.0, 1.0, 1.0, 1.0) } else { c.color(0.1, 0.1, 0.12, 1.0) }
                                } else {
                                    c.white(0.95);
                                }
                                c.fill_round(sr(c, rect(kx + 0.5, ty + 0.75, 4.5, 4.5)), c.s(2.25));
                            }
                        });
                        hits.push((Hit::Control, r));
                        x -= 32.0;
                        }
                    }
                    Item::Net => {
                        if x - 30.0 < floor { overflow.push(Hit::Net); } else {
                        let r = rect(x - 30.0, 3.0, 30.0, bh - 6.0);
                        hl(c, r, Hit::Net);
                        let (g, a) = match net.kind {
                            // Acabou de conectar: as ondas acendem uma a uma.
                            NetKind::Wifi if net_anim.is_some() => {
                                let p = net_anim.map_or(1.0, |(p, _)| p);
                                let g = match (p * 4.0) as u32 { 0 => "\u{E872}", 1 => "\u{E873}", 2 => "\u{E874}", _ => glyph::WIFI };
                                (g, 0.6 + 0.32 * ease_out(p))
                            }
                            NetKind::Wifi => (glyph::WIFI, if net.internet { 0.92 } else { 0.5 }),
                            NetKind::Ethernet => (glyph::ETHERNET, if net.internet { 0.92 } else { 0.5 }),
                            NetKind::Cellular => (glyph::CELL, 0.92),
                            NetKind::None => (glyph::WIFI, 0.3),
                        };
                        pop(c, r, Hit::Net, 0.0, &|| icon(c, &c.fonts.icon, g, r, a));
                        if net.kind == NetKind::Wifi && net.bars < 3 {
                            // Sinal fraco: risquinho laranja.
                            c.color(1.0, 0.62, 0.25, 0.95);
                            c.fill_round(sr(c, rect(r.right - 9.0, cy + 4.0, 4.0, 4.0)), c.s(2.0));
                        }
                        hits.push((Hit::Net, r));
                        x -= 32.0;
                        }
                    }
                    _ => {}
                }
            }
            x -= 2.0;
            // Informações (se não estiverem à esquerda), da direita para a esquerda.
            if !info_left {
                for it in info.iter().rev() {
                    let iw = info_w(it);
                    if x - iw < floor {
                        if !overflow.contains(&it.hit()) {
                            overflow.push(it.hit());
                        }
                        continue;
                    }
                    let r = rect(x - iw, 3.0, iw, bh - 6.0);
                    draw_info(c, *it, r);
                    hits.push((it.hit(), r));
                    x -= iw + 4.0;
                }
                if overflow.contains(&Hit::Ai) && !hits.iter().any(|(h, _)| *h == Hit::Ai) && x - 40.0 >= floor {
                    let r = rect(x - 40.0, 3.0, 40.0, bh - 6.0);
                    draw_info(c, Info::AiLabel, r);
                    hits.push((Hit::Ai, r));
                    x -= 44.0;
                }
                if hits.iter().any(|(h, _)| *h == Hit::Ai) {
                    overflow.retain(|h| *h != Hit::Ai);
                }
            }
            // Bandeja (da direita para a esquerda, na ordem em que os programas abriram).
            if !icons.is_empty() && x - 26.0 - gap >= floor {
                if floating {
                    x -= gap;
                } else {
                    c.white(0.18);
                    c.fill_round(sr(c, rect(x - 1.0, 9.0, 1.0, bh - 18.0)), 0.0);
                    x -= 6.0;
                }
            }
            for (i, bmp) in icons.iter().rev() {
                if x - 26.0 < floor {
                    overflow.push(Hit::Tray(*i));
                    continue;
                }
                let r = rect(x - 26.0, 3.0, 26.0, bh - 6.0);
                hl(c, r, Hit::Tray(*i));
                if let Some(b) = bmp {
                    let ir = rect(r.left + 5.0, cy - 8.0, 16.0, 16.0);
                    pop(c, r, Hit::Tray(*i), 0.0, &|| unsafe {
                        c.d2d.DrawBitmap(b, Some(&sr(c, ir)), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
                    });
                }
                hits.push((Hit::Tray(*i), r));
                x -= 26.0;
            }
            if !overflow.is_empty() {
                let left = (x - 43.0).max(right_edge);
                let r = rect(left, 3.0, 39.0, bh - 6.0);
                hl(c, r, Hit::More);
                c.white(0.95);
                text::draw(c.d2d, &c.fonts.button, c.brush, "Mais", sr(c, r));
                hits.push((Hit::More, r));
            }
        })?;
        // Onde cada ícone da bandeja ficou na tela (os programas perguntam).
        if let Some(tr) = tray.as_deref_mut() {
            let more = hits.iter().find(|(h, _)| *h == Hit::More).map(|(_, r)| r);
            for h in &overflow {
                if let (Hit::Tray(i), Some(r)) = (*h, more)
                    && let Some(icon) = tr.icons.get_mut(i) {
                    icon.screen = RECT {
                        left: self.win.rect.left + (r.left * s) as i32,
                        top: self.win.rect.top + (r.top * s) as i32,
                        right: self.win.rect.left + (r.right * s) as i32,
                        bottom: self.win.rect.top + (r.bottom * s) as i32,
                    };
                }
            }
            for (h, r) in &hits {
                if let Hit::Tray(i) = h {
                    if let Some(ic) = tr.icons.get_mut(*i) {
                        ic.screen = RECT {
                            left: self.win.rect.left + (r.left * s) as i32,
                            top: self.win.rect.top + (r.top * s) as i32,
                            right: self.win.rect.left + (r.right * s) as i32,
                            bottom: self.win.rect.top + (r.bottom * s) as i32,
                        };
                    }
                }
            }
        }
        // Grupos de vidro para o próximo quadro: esquerda, bandeja, status e relógio.
        let pills = group_pills(&hits, name_rect, bh);
        let changed = self.floating && pills != self.pills;
        self.pills = pills;
        self.hits = hits;
        self.overflow = overflow;
        self.frames += 1;
        self.dirty = changed;
        // Dica do ícone da bandeja.
        self.update_tip(gpu, capture, quality, tray.as_deref(), now)?;
        // Painel aberto.
        if self.panel.as_ref().is_some_and(|p| p.dirty || p.win.bg_dirty) {
            self.draw_panel(gpu, capture, quality, prod)?;
        }
        Ok(())
    }

    fn update_tip(&mut self, gpu: &Gpu, capture: Option<&Capture>, quality: Quality, tray: Option<&Tray>, now: Instant) -> windows_core::Result<()> {
        let want = match (self.hover_since, tray) {
            (Some((Hit::Tray(i), since)), Some(tr)) if now.duration_since(since) >= TIP_DELAY && self.panel.is_none() => {
                let r = self.hits.iter().find(|(h, _)| *h == Hit::Tray(i)).map(|(_, r)| *r);
                tr.icons.get(i).filter(|ic| !ic.tip.is_empty()).zip(r).map(|(ic, r)| (ic.tip.clone(), r))
            }
            (Some((Hit::Desktop, since)), _) if now.duration_since(since) >= TIP_DELAY && self.panel.is_none() => {
                let r = self.hits.iter().find(|(h, _)| *h == Hit::Desktop).map(|(_, r)| *r);
                r.map(|r| (vitral_core::i18n::tr("Mostrar a área de trabalho").into_owned(), r))
            }
            (Some((h @ (Hit::Trash | Hit::Panel), since)), _) if now.duration_since(since) >= TIP_DELAY && self.panel.is_none() => {
                let r = self.hits.iter().find(|(x, _)| *x == h).map(|(_, r)| *r);
                let t = if h == Hit::Trash { crate::shellitems::trash_tip() } else { vitral_core::i18n::tr("Painel de Controle do Windows (botão direito: atalhos)").into_owned() };
                r.map(|r| (t, r))
            }
            (Some((Hit::Assistant, since)), _) if now.duration_since(since) >= TIP_DELAY && self.panel.is_none() => {
                let r = self.hits.iter().find(|(h, _)| *h == Hit::Assistant).map(|(_, r)| *r);
                r.map(|r| {
                    let k = crate::assistant::key_name();
                    (if k.is_empty() { vitral_core::i18n::tr("Assistente").into_owned() } else { crate::text::trf("Assistente ({})", k) }, r)
                })
            }
            (Some((h @ (Hit::Settings | Hit::Control | Hit::PowerMenu | Hit::Start), since)), _) if now.duration_since(since) >= TIP_DELAY && self.panel.is_none() => {
                let r = self.hits.iter().find(|(x, _)| *x == h).map(|(_, r)| *r);
                let t = match (h, &self.new_version) {
                    (Hit::Settings, Some(v)) => crate::text::trf("Configurações do VitralNT · versão {} disponível", v),
                    (Hit::Settings, None) => vitral_core::i18n::tr("Configurações do VitralNT").into_owned(),
                    (Hit::Control, _) => vitral_core::i18n::tr("Central de controle: rede, som, brilho e microfone").into_owned(),
                    (Hit::PowerMenu, _) => vitral_core::i18n::tr("Desligar, reiniciar, suspender ou bloquear").into_owned(),
                    _ => vitral_core::i18n::tr("Busca rápida").into_owned(),
                };
                r.map(|r| (t, r))
            }
            _ => None,
        };
        let Some((text, r)) = want else {
            self.tip = None;
            return Ok(());
        };
        if self.tip.as_ref().is_some_and(|t| t.text == text) {
            return Ok(());
        }
        let s = self.scale;
        // Balão de várias linhas (a lixeira mostra os últimos apagados): a primeira em destaque.
        let lines: Vec<String> = text.lines().take(8).map(str::to_string).collect();
        let longest = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        let tw = (longest as f32 * 6.8 + 24.0).clamp(60.0, 360.0);
        let th = if lines.len() > 1 { 12.0 + 19.0 * lines.len() as f32 } else { 28.0 };
        let cx = self.win.rect.left as f32 + (r.left + r.right) * 0.5 * s;
        let m = sys::monitor_info(self.hmon).rcMonitor;
        let left = (cx - tw * s * 0.5).clamp(m.left as f32 + 4.0, m.right as f32 - tw * s - 4.0) as i32;
        let top = self.win.rect.bottom + (4.0 * s) as i32;
        let rc = RECT { left, top, right: left + (tw * s) as i32, bottom: top + (th * s) as i32 };
        let mut win = GlassWin::new(gpu, rc, s, false, self.prints, panel_params(8.0))?;
        win.show_animated(false, 0.5, 0.0);
        let (w, h) = win.size_px();
        win.draw(gpu, capture, quality, ShapeRect { x: 0.0, y: 0.0, w, h }, None, |c| {
            if lines.len() == 1 {
                c.white(0.95);
                text::draw(c.d2d, &c.fonts.body_center, c.brush, &lines[0], rect(0.0, 0.0, w, h));
                return;
            }
            let last = lines.len() - 1;
            for (i, l) in lines.iter().enumerate() {
                c.white(if i == 0 { 0.97 } else if i == last { 0.55 } else { 0.8 });
                let f = if i == 0 { &c.fonts.button } else { &c.fonts.small };
                text::draw(c.d2d, f, c.brush, l, rect(c.s(12.0), c.s(6.0 + 19.0 * i as f32), w - c.s(24.0), c.s(19.0)));
            }
        })?;
        self.tip = Some(Tip { _win: win, text });
        Ok(())
    }

    // ---------- painéis ----------

    fn open_panel(&mut self, gpu: &Gpu, kind: PanelKind, anchor: D2D_RECT_F) -> windows_core::Result<()> {
        // Tira o painel do lugar antes de destruí-lo: ao fechar, a janela ainda recebe
        // mensagens (perdeu o foco) e não pode achar o painel pela metade.
        let old = self.panel.take();
        let same = old.as_ref().is_some_and(|p| p.kind == kind);
        fade_panel(old);
        if same {
            return Ok(());
        }
        self.untuck();
        self.tip = None;
        let s = self.scale;
        let audio = if matches!(kind, PanelKind::Sound | PanelKind::Control) { AudioView::load() } else { AudioView::default() };
        let (pw, ph) = match kind {
            PanelKind::Net => (330.0, 316.0),
            PanelKind::Sound => (330.0, 178.0 + audio.extra_h()),
            PanelKind::Power => (330.0, 226.0),
            PanelKind::Control => (360.0, 420.0),
            PanelKind::Ai => (360.0, 200.0),
            PanelKind::Dev => (360.0, 64.0 + 62.0 * self.dev.lock().unwrap().len().clamp(1, 8) as f32),
            PanelKind::Calendar => (if self.cal_wide { 680.0 } else { 320.0 }, 570.0),
            PanelKind::Focus => (360.0, 476.0),
            PanelKind::Weather => (340.0, 380.0),
        };
        let m = sys::monitor_info(self.hmon).rcMonitor;
        let ax = self.win.rect.left as f32 + anchor.right * s;
        // Itens da metade esquerda: o painel abre alinhado pela borda esquerda do botão.
        let ax_left = (anchor.left + anchor.right) * 0.5 < self.win.size_px().0 / s * 0.5;
        let ax_l = self.win.rect.left as f32 + anchor.left * s;
        let top = self.win.rect.bottom + (6.0 * s) as i32;
        let s = s.min((m.right - m.left - 12).max(1) as f32 / pw)
            .min((m.bottom - top - 6).max(1) as f32 / ph);
        let min_left = m.left as f32 + 6.0;
        let left = (if ax_left { ax_l } else { ax - pw * s }).clamp(min_left, (m.right as f32 - pw * s - 6.0).max(min_left)) as i32;
        let rc = RECT { left, top, right: left + (pw * s).round().max(1.0) as i32, bottom: top + (ph * s).round().max(1.0) as i32 };
        let mut win = GlassWin::new(gpu, rc, s, true, self.prints, panel_params(16.0))?;
        win.music_tint = kind == PanelKind::Control;
        // Desce da barra: cresce a partir da borda de cima, do lado do botão que abriu.
        win.show_animated(true, if ax_left { 0.1 } else { 0.9 }, 0.0);
        let data = Arc::new(Mutex::new(PanelData::default()));
        if matches!(kind, PanelKind::Net | PanelKind::Power | PanelKind::Control) {
            // Rádios e brilho externo demoram: busca fora da interface.
            let d = data.clone();
            let hmon = self.hmon.0 as isize;
            let notify = self.notify.0 as isize;
            std::thread::spawn(move || {
                let r = vitral_system::radios::query();
                d.lock().unwrap().radios = Some(r);
                let ext = vitral_system::brightness::ddc_get(HMONITOR(hmon as *mut _));
                d.lock().unwrap().ext_brightness = ext;
                unsafe {
                    let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PANEL_DATA, WPARAM(0), LPARAM(0));
                }
            });
        }
        let edits = match kind {
            PanelKind::Focus => vec![
                TextEdit::new("Nova tarefa…", false),
                TextEdit::new("Escreva sua nota…", true),
                TextEdit::new("Lembrar de… (ex.: ligar 15:30)", false),
            ],
            PanelKind::Calendar | PanelKind::Weather => vec![TextEdit::new("https://…/basic.ics", false), TextEdit::new("Ex.: Curitiba", false)],
            PanelKind::Net | PanelKind::Control => vec![TextEdit::password("Senha da rede")],
            PanelKind::Sound | PanelKind::Power | PanelKind::Ai | PanelKind::Dev => Vec::new(),
        };
        self.panel = Some(Panel {
            kind,
            win,
            mouse: None,
            month: 0,
            drag: None,
            hits: Vec::new(),
            data,
            opened: Instant::now(),
            dirty: true,
            tab: 0,
            edits,
            focus_edit: None,
            note_open: None,
            hint: None,
            scroll: 0.0,
            content_h: 0.0,
            day: None,
            setup: false,
            surrogate: None,
            kfocus: None,
            shown_secs: None,
            audio,
            ai_keys: Vec::new(),
            pick: None,
        });
        Ok(())
    }

    /// Demonstração: abre um painel como se tivesse clicado.
    pub fn demo_panel(&mut self, gpu: &Gpu, kind: PanelKind, tab: u8) {
        let w = self.win.size_px().0 / self.scale;
        let _ = self.open_panel(gpu, kind, rect(w - 160.0, 3.0, 150.0, BAR_H - 6.0));
        if let Some(p) = &mut self.panel {
            p.tab = tab;
            // Calendário com a configuração da agenda aberta (demonstração).
            if kind == PanelKind::Calendar && tab == 1 {
                p.setup = true;
            }
            // Listas inventadas: nada do PC de quem grava a demonstração.
            if matches!(kind, PanelKind::Net | PanelKind::Control) && tab > 0 {
                use vitral_system::{btdevices::BtDevice, wlan::{Listing, Network, Security}};
                let mut d = p.data.lock().unwrap();
                d.wifi = Some(Listing::Networks(vec![
                    Network::sample("Casa 5G", 92, Security::Wpa2, true, true),
                    Network::sample("Escritório", 74, Security::Wpa3, false, false),
                    Network::sample("Café da praça", 58, Security::Open, false, false),
                    Network::sample("Vizinho", 31, Security::Wpa2, false, false),
                ]));
                d.devices = Some(vec![
                    BtDevice::sample("Fone sem fio", true, Some(80), true),
                    BtDevice::sample("Caixa de som", false, None, true),
                    BtDevice::sample("Mouse", true, Some(55), false),
                    BtDevice::sample("Teclado", false, None, false),
                ]);
                p.pick = Some("Escritório".as_bytes().to_vec());
            }
        }
    }

    /// Atalho da central de controle: abre embaixo do botão dela (ou no canto) e fecha se já
    /// estiver aberta.
    /// A cor da música mudou: a Central de controle aberta redesenha o vidro.
    pub fn music_tint_changed(&mut self) {
        if let Some(p) = self.panel.as_mut().filter(|p| p.kind == PanelKind::Control) {
            p.dirty = true;
        }
    }

    pub fn toggle_control(&mut self, gpu: &Gpu) {
        if self.panel.as_ref().is_some_and(|p| p.kind == PanelKind::Control) {
            fade_panel(self.panel.take());
            crate::app::schedule_trim();
            self.dirty = true;
            return;
        }
        let w = self.win.size_px().0 / self.scale;
        let r = self.hits.iter().find(|(h, _)| *h == Hit::Control).map_or(rect(w - 160.0, 3.0, 150.0, BAR_H - 6.0), |(_, r)| *r);
        let _ = self.open_panel(gpu, PanelKind::Control, r);
        if let Some(p) = &mut self.panel {
            // Pelo teclado: já começa com o primeiro item escolhido.
            p.kfocus = p.hits.first().map(|(h, _)| *h).or(Some(PHit::Wifi));
        }
        self.dirty = true;
    }

    pub fn panel_hwnd(&self) -> Option<HWND> {
        self.panel.as_ref().map(|p| p.win.hwnd)
    }

    fn draw_panel(&mut self, gpu: &Gpu, capture: Option<&Capture>, quality: Quality, prod: Option<&Prod>) -> windows_core::Result<()> {
        if self.panel.as_ref().is_some_and(|p| p.kind == PanelKind::Ai) {
            self.ensure_ai_icons(gpu);
        }
        let ai_icons = self.ai_icons.clone().unwrap_or_default();
        let weather_on = self.weather_on;
        let ai = self.ai.lock().unwrap().clone();
        let dev = self.dev.lock().unwrap().clone();
        let dw = self.dwrite.clone();
        let (ai_pinned, ai_hidden) = (self.ai_pinned.clone(), self.ai_hidden.clone());
        let (net, vol, bat, bright_self) = (self.net.clone(), self.volume, self.battery, self.brightness);
        let Some(p) = self.panel.as_mut() else { return Ok(()) };
        if p.kind == PanelKind::Sound && p.drag.is_none() && p.audio.loaded.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            let before = p.audio.before.take();
            p.audio = AudioView::load();
            p.audio.before = before;
        }
        let kfocus = p.kfocus;
        let Panel { win, mouse, hits: phits, data, kind, month, tab, edits, focus_edit, note_open, hint, scroll, content_h, day, setup, dirty, shown_secs, audio, ai_keys, pick, .. } = p;
        let (w, h) = win.size_px();
        let s = win.scale;
        let shape = ShapeRect { x: 0.0, y: 0.0, w, h };
        let cursor = mouse.map(|(x, y)| (x * s, y * s));
        let hover = mouse.and_then(|(x, y)| phits.iter().find(|(_, r)| inside(r, x, y)).map(|(h, _)| *h));
        let mut hits: Vec<(PHit, D2D_RECT_F)> = Vec::new();
        let d = data.lock().unwrap();
        let (radios, ext, bt_denied) = (d.radios, d.ext_brightness, d.bt_denied);
        let list = (*tab > 0 && matches!(*kind, PanelKind::Net | PanelKind::Control)).then(|| (d.wifi.clone(), d.devices.clone(), d.busy.clone(), d.note));
        drop(d);
        let bright = bright_self.or(ext);
        let (pw, ph) = (w / s, h / s);
        let now = Instant::now();
        let kind = *kind;
        if kind == PanelKind::Focus {
            *shown_secs = prod.and_then(|pr| pr.pomo.left(now)).map(|l| (l.as_millis() as u64).div_ceil(1000));
        }
        let mut ch = 0.0;
        let today = prod::now_min().div_euclid(1440);
        win.draw(gpu, capture, quality, shape, cursor, |c| { match kind {
            PanelKind::Net | PanelKind::Control if list.is_some() => {
                if let Some((wifi, devices, busy, note)) = &list {
                    let v = ListView { busy: busy.as_deref(), note: *note, first: scroll.max(0.0) as usize };
                    ch = if *tab == TAB_DEVICES {
                        draw_devices(c, pw, &mut hits, hover, devices.as_deref(), &v)
                    } else {
                        draw_networks(c, &dw, pw, &mut hits, hover, wifi.as_ref(), &v, pick.as_deref(), &mut edits[0], focus_edit.is_some())
                    };
                }
            }
            PanelKind::Net => ch = draw_net(c, pw, &mut hits, hover, radios, &net, bt_denied),
            PanelKind::Sound => ch = draw_sound(c, pw, &mut hits, hover, vol, audio),
            PanelKind::Power => ch = draw_power(c, pw, &mut hits, hover, bat, bright),
            PanelKind::Control => ch = draw_control(c, pw, &mut hits, hover, &ControlView { radios, net: &net, bt_denied, vol, bat, bright, audio }),
            PanelKind::Ai => ch = draw_ai(c, pw, &mut hits, hover, &ai, &ai_pinned, &ai_hidden, ai_keys, &ai_icons),
            PanelKind::Dev => draw_dev(c, pw, &mut hits, hover, &dev),
            PanelKind::Calendar => {
                // Ampliado: o mês e o dia à esquerda, os próximos 14 dias à direita.
                let lw = if pw > 400.0 { 320.0 } else { pw };
                let y = draw_calendar(c, lw, &mut hits, hover, *month, *day, prod);
                let wide_btn = rect(lw - 14.0 - 92.0, 14.0, 28.0, 28.0);
                {
                    let a = crate::hoverfx::mix(&wide_btn, hover == Some(PHit::CalWide), 0.0, 0.15);
                    if a > 0.002 {
                        c.white(a);
                        c.fill_round(sr(c, wide_btn), c.s(8.0));
                    }
                }
                c.white(0.85);
                text::draw(c.d2d, &c.fonts.icon, c.brush, if pw > 400.0 { glyph::LEFT } else { glyph::RIGHT }, sr(c, wide_btn));
                hits.push((PHit::CalWide, wide_btn));
                let v = CalView { prod, day: day.unwrap_or(today), setup: *setup, weather_on, focus_edit: *focus_edit, weather_only: false };
                prodpanel::draw_cal_extra(c, &dw, lw, y, &mut hits, hover, &v, edits);
                if pw > 400.0 {
                    prodpanel::draw_upcoming(c, lw, pw - lw, today, prod);
                }
            }
            PanelKind::Weather if *setup => {
                let v = CalView { prod, day: today, setup: true, weather_on, focus_edit: *focus_edit, weather_only: true };
                ch = prodpanel::draw_cal_extra(c, &dw, pw, 4.0, &mut hits, hover, &v, edits);
            }
            PanelKind::Weather => ch = prodpanel::draw_weather(c, pw, &mut hits, hover, prod),
            PanelKind::Focus => {
                if let Some(pr) = prod {
                    let v = FocusView { tab: *tab, prod: pr, note_open: *note_open, hint: hint.as_deref(), scroll: *scroll, now, focus_edit: *focus_edit };
                    ch = prodpanel::draw_focus(c, &dw, pw, ph, &mut hits, hover, &v, edits);
                }
            }
        }
            // Anel do item escolhido pelo teclado.
            if let Some(r) = kfocus.and_then(|f| hits.iter().find(|(h, _)| *h == f)).map(|(_, r)| *r) {
                let e = 3.0;
                let rr = rect(r.left - e, r.top - e, r.right - r.left + e * 2.0, r.bottom - r.top + e * 2.0);
                let rad = ((rr.bottom - rr.top) * 0.5).min((rr.right - rr.left) * 0.5).min(18.0);
                c.accent(0.95);
                unsafe {
                    c.d2d.DrawRoundedRectangle(
                        &windows::Win32::Graphics::Direct2D::D2D1_ROUNDED_RECT { rect: sr(c, rr), radiusX: c.s(rad), radiusY: c.s(rad) },
                        c.brush,
                        c.s(2.0),
                        None,
                    );
                }
            }
        })?;
        *phits = hits;
        *content_h = ch;
        *dirty = false;
        if matches!(kind, PanelKind::Ai | PanelKind::Net | PanelKind::Sound | PanelKind::Power | PanelKind::Weather | PanelKind::Control) && ch > 0.0 && (ch - ph).abs() > 2.0 {
            // O conteúdo mudou de tamanho: ajusta a janela e redesenha.
            let m = sys::monitor_info(self.hmon).rcMonitor;
            let mut rc = win.rect;
            rc.bottom = (rc.top + (ch * s) as i32).min(m.bottom - 6);
            if rc.bottom != win.rect.bottom {
                let _ = win.move_to(gpu, rc);
                *dirty = true;
            }
        }
        Ok(())
    }

    // ---------- eventos ----------

    fn hit(&self, x: f32, y: f32) -> Option<(Hit, D2D_RECT_F)> {
        self.hits.iter().find(|(_, r)| inside(r, x, y)).copied()
    }

    /// Mensagens da janela da barra.
    pub fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM, gpu: Option<&Gpu>, tray: Option<&Tray>, volume: Option<&vitral_system::volume::VolumeWatcher>, settings: &mut Settings) -> (Option<LRESULT>, Request) {
        let s = self.scale;
        let pt = || ((lp.0 & 0xffff) as i16 as f32 / s, ((lp.0 >> 16) & 0xffff) as i16 as f32 / s);
        let mut req = Request::None;
        let r = match msg {
            WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
            WM_MOUSEMOVE => {
                let (x, y) = pt();
                self.mouse = Some((x, y));
                if !self.tracking {
                    let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
                    self.tracking = unsafe { TrackMouseEvent(&mut tme).is_ok() };
                }
                if self.tucked {
                    // Encostou no topo: a barra volta depois de um instante.
                    self.edge_since.get_or_insert(Instant::now());
                    return (Some(LRESULT(0)), req);
                }
                if self.drag_to(x) {
                    self.dirty = true;
                    return (Some(LRESULT(0)), req);
                }
                let h = self.hit(x, y).map(|(h, _)| h);
                if h != self.hover_since.map(|(h, _)| h) {
                    self.hover_since = h.map(|h| (h, Instant::now()));
                    self.tip_tried = false;
                    self.tip = None;
                    if let (Some(Hit::Tray(i)), Some(tr)) = (h, tray) {
                        tr.click(i, tray::Button::Hover, self.cursor_screen());
                    }
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
                let (x, y) = pt();
                self.pressed = self.hit(x, y).map(|(h, _)| h);
                self.drag = None;
                if msg == WM_LBUTTONDOWN && !self.tucked {
                    if let Some((hit, item)) = self.pressed.and_then(|h| h.item().map(|i| (h, i))).filter(|(_, i)| *i != Item::Focus) {
                        self.drag = Some(Drag { item, hit, from: x, moved: false });
                        unsafe {
                            SetCapture(self.hwnd);
                        }
                    }
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED => {
                // Outra janela tomou o mouse no meio do arrasto.
                self.drag = None;
                None
            }
            0x02A3 /* WM_MOUSELEAVE */ => {
                self.edge_since = None;
                self.pressed = None;
                self.tracking = false;
                self.mouse = None;
                self.hover_since = None;
                self.tip = None;
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_LBUTTONDBLCLK => {
                let (x, y) = pt();
                self.pressed = None;
                self.hover_since = None;
                self.tip = None;
                if let Some(d) = self.drag.take() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    if d.moved {
                        self.save_order(settings);
                        self.dirty = true;
                        return (Some(LRESULT(0)), req);
                    }
                }
                if self.tucked {
                    return (Some(LRESULT(0)), req);
                }
                match self.hit(x, y) {
                    Some((Hit::Tray(i), _)) => {
                        if let Some(tr) = tray {
                            let b = match msg {
                                WM_RBUTTONUP => tray::Button::Right,
                                WM_LBUTTONDBLCLK => tray::Button::Double,
                                _ => tray::Button::Left,
                            };
                            tr.click(i, b, self.cursor_screen());
                        }
                    }
                    Some((Hit::More, r)) if msg == WM_LBUTTONUP => req = self.open_overflow(r, gpu, tray),
                    Some((Hit::Start, r)) if msg == WM_RBUTTONUP => self.system_menu(r),
                    Some((h @ (Hit::Trash | Hit::Panel), r)) if msg == WM_RBUTTONUP => {
                        let x = self.win.rect.left + (r.left * s) as i32;
                        let y = self.win.rect.top + (r.bottom * s) as i32 + (4.0 * s) as i32;
                        if h == Hit::Trash {
                            crate::shellitems::trash_menu(self.hwnd, x, y);
                        } else {
                            crate::shellitems::control_menu(self.hwnd, x, y);
                        }
                    }
                    Some((h, r)) if msg == WM_LBUTTONUP => req = self.activate_hit(h, r, gpu),
                    h if msg == WM_RBUTTONUP => req = self.menu(settings, h.and_then(|(h, _)| h.item())),
                    _ => {}
                }
                self.dirty = true;
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                // Rodinha sobre a barra (som): volume.
                let (sx, sy) = self.cursor_screen_xy();
                let x = (sx - self.win.rect.left) as f32 / s;
                let y = (sy - self.win.rect.top) as f32 / s;
                if matches!(self.hit(x, y), Some((Hit::Volume, _))) {
                    let delta = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
                    if let Some(v) = volume {
                        if let Some((level, _)) = v.get() {
                            v.set(((level * 50.0).round() + delta) / 50.0);
                        }
                    }
                }
                Some(LRESULT(0))
            }
            m if m == WM_APP_BAR_APPBAR => {
                match wp.0 as u32 {
                    ABN_POSCHANGED => self.update_appbar(),
                    // O aviso do Windows de "tela cheia acabou" às vezes nunca chega (e camadas
                    // transparentes de tela inteira também disparam o de "começou"): quem decide
                    // é a checagem do app, a mesma da ilha.
                    ABN_FULLSCREENAPP => {}
                    _ => {}
                }
                Some(LRESULT(0))
            }
            _ => None,
        };
        (r, req)
    }

    /// Arrastando um item: troca de lugar com os vizinhos do mesmo lado. `false` = não há arrasto.
    fn drag_to(&mut self, x: f32) -> bool {
        let Some(d) = &mut self.drag else { return false };
        if !d.moved && (x - d.from).abs() < 10.0 {
            return false;
        }
        if !std::mem::replace(&mut d.moved, true) {
            self.tip = None;
            self.hover_since = None;
        }
        let item = d.item;
        let list = if self.left.contains(&item) { &mut self.left } else { &mut self.right };
        // Onde cada vizinho está agora (as áreas de trabalho contam como um item só).
        let mut boxes: Vec<(Item, f32, f32)> = Vec::new();
        for (h, r) in &self.hits {
            let Some(i) = h.item().filter(|i| *i != item && list.contains(i)) else { continue };
            match boxes.iter_mut().find(|b| b.0 == i) {
                Some(b) => (b.1, b.2) = (b.1.min(r.left), b.2.max(r.right)),
                None => boxes.push((i, r.left, r.right)),
            }
        }
        boxes.sort_by(|a, b| a.1.total_cmp(&b.1));
        let before = boxes.iter().find(|b| (b.1 + b.2) * 0.5 > x).map(|b| b.0);
        move_item(list, item, before, boxes.last().map(|b| b.0));
        true
    }

    fn activate_hit(&mut self, h: Hit, r: D2D_RECT_F, gpu: Option<&Gpu>) -> Request {
        match h {
        Hit::Start => return Request::Start,
        Hit::Assistant => return Request::Assistant,
        Hit::Desktop => sys::toggle_desktop(self.hmon),
        Hit::Trash => crate::shellitems::open_trash(),
        Hit::Panel => crate::shellitems::open_control_panel(),
        Hit::Settings => return Request::Preferences,
        Hit::PowerMenu => self.power_menu(r),
        Hit::App => {}
        Hit::Desk(i) => {
            if let Some((_, cur)) = self.desks {
                vitral_shell::vdesk::switch(i as i32 - cur as i32);
                self.check_desks();
            }
        }
        Hit::Clock => {
            self.cal_anchor = r;
            if let Some(g) = gpu {
                let _ = self.open_panel(g, PanelKind::Calendar, r);
            }
        }
        Hit::Weather => {
            if let Some(g) = gpu {
                let _ = self.open_panel(g, PanelKind::Weather, r);
                // Veio do convite: já abre com o campo da cidade pronto para digitar.
                if self.weather_invite {
                    if let Some(p) = &mut self.panel {
                        p.setup = true;
                        p.focus_edit = Some(prodpanel::F_CITY);
                    }
                }
            }
        }
        Hit::Focus => {
            if let Some(g) = gpu {
                let _ = self.open_panel(g, PanelKind::Focus, r);
            }
        }
        Hit::Dev => {
            if let Some(g) = gpu {
                let _ = self.open_panel(g, PanelKind::Dev, r);
            }
        }
        Hit::Ai => {
            if let Some(g) = gpu {
                let _ = self.open_panel(g, PanelKind::Ai, r);
                self.ai_at = None;
                self.refresh_ai();
            }
        }
        Hit::Control => {
            if let Some(g) = gpu {
                let _ = self.open_panel(g, PanelKind::Control, r);
            }
        }
        Hit::Net | Hit::Volume | Hit::Battery => {
            let kind = match h {
                Hit::Net => PanelKind::Net,
                Hit::Volume => PanelKind::Sound,
                _ => PanelKind::Power,
            };
            if let Some(g) = gpu {
                let _ = self.open_panel(g, kind, r);
            }
        }
        Hit::Stats => open_uri("taskmgr.exe"),
        Hit::Lang => self.lang_menu(r),
        Hit::Tray(_) | Hit::More => {}
        }
        Request::None
    }

    fn open_overflow(&mut self, r: D2D_RECT_F, gpu: Option<&Gpu>, tray: Option<&Tray>) -> Request {
        #[derive(Clone, Copy)]
        enum Choice {
            Control(Hit),
            Icon(HWND, u32, Option<windows_core::GUID>, tray::Button),
        }
        let mut choices = Vec::new();
        let x = self.win.rect.left + (r.right * self.scale) as i32;
        let y = self.win.rect.bottom + 4;
        let command = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return Request::None };
            for h in self.overflow.iter().copied() {
                let label = match h {
                    Hit::Desk(i) => Some(self.desk_names.get(i).filter(|n| !n.is_empty())
                        .map_or_else(|| format!("Área de trabalho {}", i + 1), |n| format!("Área {} · {n}", i + 1))),
                    Hit::Net => Some("Rede".into()),
                    Hit::Control => Some("Central de controle".into()),
                    Hit::Volume => Some("Volume".into()),
                    Hit::Battery => Some("Bateria".into()),
                    Hit::Lang => self.lang.as_ref().map(|(l, _)| crate::text::trf("Teclado: {}", l)),
                    Hit::Weather if self.weather_invite => Some("Escolha sua cidade".into()),
                    Hit::Weather => Some("Clima".into()),
                    Hit::Focus => Some("Foco e produtividade".into()),
                    Hit::Dev => Some("Servidores de desenvolvimento".into()),
                    Hit::Ai => Some("Uso das IAs".into()),
                    Hit::Stats => Some(vitral_core::i18n::tr("CPU, memória e rede").into()),
                    Hit::Tray(i) => tray.and_then(|t| t.icons.get(i)).map(|icon| {
                        icon.tip.lines().next().filter(|tip| !tip.is_empty()).map_or_else(|| crate::text::trf("Ícone da bandeja {}", &(i + 1).to_string()), str::to_owned)
                    }),
                    _ => None,
                };
                let Some(label) = label else { continue };
                let label = label.replace('&', "&&");
                if let Hit::Tray(index) = h {
                    let Some(icon) = tray.and_then(|t| t.icons.get(index)) else { continue };
                    let Ok(sub) = CreatePopupMenu() else { continue };
                    choices.push(Choice::Icon(icon.owner, icon.id, icon.guid, tray::Button::Left));
                    let _ = AppendMenuW(sub, MF_STRING, choices.len(), &crate::text::tw("Abrir ícone"));
                    choices.push(Choice::Icon(icon.owner, icon.id, icon.guid, tray::Button::Right));
                    let _ = AppendMenuW(sub, MF_STRING, choices.len(), &crate::text::tw("Menu do ícone"));
                    let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw(&label));
                } else {
                    choices.push(Choice::Control(h));
                    let _ = AppendMenuW(menu, MF_STRING, choices.len(), &crate::text::tw(&label));
                }
            }
            let _ = SetForegroundWindow(self.hwnd);
            let selected = crate::menu::track(menu, TPM_RIGHTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON, x, y, self.hwnd);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            selected
        };
        match command.checked_sub(1).and_then(|id| choices.get(id)).copied() {
            Some(Choice::Icon(owner, id, guid, button)) => Request::TrayOverflow(owner, id, guid, button, POINT { x, y }),
            Some(Choice::Control(h)) => self.activate_hit(h, r, gpu),
            None => Request::None,
        }
    }

    fn cursor_screen_xy(&self) -> (i32, i32) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        (p.x, p.y)
    }

    fn cursor_screen(&self) -> POINT {
        let (x, y) = self.cursor_screen_xy();
        POINT { x, y }
    }

    /// Menu do sistema (botão direito no logo): atalhos do Windows e energia, em vidro.
    /// Escolher o idioma do teclado (da janela em uso).
    fn lang_menu(&mut self, r: D2D_RECT_F) {
        const C_PREFS: usize = 1;
        const C_LANG: usize = 10;
        let target = self.lang_hwnd;
        let list = crate::sys::keyboard_layouts(target);
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for (k, l) in list.iter().enumerate().take(30) {
                let label = if l.layout.is_empty() { l.language.clone() } else { format!("{}\t{}", l.language, l.layout) };
                let flag = if l.current { MF_STRING | MF_CHECKED | MENU_ITEM_FLAGS(MFT_RADIOCHECK.0) } else { MF_STRING };
                let _ = AppendMenuW(menu, flag, C_LANG + k, &HSTRING::from(label.replace('&', "&&")));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, C_PREFS, &crate::text::tw("Adicionar ou remover idiomas…"));
            crate::menu::set_icon(menu, C_PREFS, '\u{E775}');
            let x = self.win.rect.left + ((r.right * self.scale) as i32);
            let y = self.win.rect.top + ((r.bottom * self.scale) as i32) + (4.0 * self.scale) as i32;
            let _ = SetForegroundWindow(self.hwnd);
            let c = crate::menu::track(menu, TPM_RIGHTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON, x, y, self.hwnd);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            c
        };
        match cmd {
            C_PREFS => open_uri("ms-settings:regionlanguage"),
            c if c >= C_LANG => {
                if let Some(l) = list.get(c - C_LANG) {
                    log::info!("teclado: trocando para {} ({:#x})", l.language, l.hkl);
                    crate::sys::switch_keyboard(target, l.hkl);
                    unsafe {
                        let _ = SetForegroundWindow(target);
                    }
                    // O Windows troca o layout logo depois: confere de novo em seguida.
                    self.lang = None;
                }
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn system_menu(&mut self, r: D2D_RECT_F) {
        const ITEMS: &[(&str, &str, char)] = &[
            ("Sobre este computador", "ms-settings:about", '\u{E7F4}'),
            ("Configurações do Windows", "ms-settings:", '\u{E713}'),
            ("Apps instalados", "ms-settings:appsfeatures", '\u{E71D}'),
            ("Windows Update", "ms-settings:windowsupdate", '\u{E895}'),
            ("", "", ' '),
            ("Explorador de Arquivos\tWin+E", "explorer.exe", '\u{EC50}'),
            ("Gerenciador de Tarefas\tCtrl+Shift+Esc", "taskmgr.exe", '\u{E9D9}'),
            ("Terminal", "terminal", '\u{E756}'),
            ("Executar…\tWin+R", "shell:::{2559a1f3-21d7-11d4-bdaf-00c04f60b9f0}", '\u{E7C4}'),
            ("Gerenciamento do computador", "compmgmt.msc", '\u{E7EF}'),
            ("", "", ' '),
            ("Bloquear\tWin+L", "bloquear", '\u{E72E}'),
            ("Sair da conta", "sair", '\u{F3B1}'),
            ("Suspender", "suspender", '\u{E708}'),
            ("Reiniciar", "reiniciar", '\u{E777}'),
            ("Desligar", "desligar", '\u{E7E8}'),
        ];
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for (i, (label, _, icon)) in ITEMS.iter().enumerate() {
                if label.is_empty() {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                } else {
                    let (text, accel) = label.split_once('\t').unwrap_or((label, ""));
                    let full = if accel.is_empty() { vitral_core::i18n::tr(text).into_owned() } else { format!("{}\t{accel}", vitral_core::i18n::tr(text)) };
                    let _ = AppendMenuW(menu, MF_STRING, i + 1, &HSTRING::from(full));
                    crate::menu::set_icon(menu, i + 1, *icon);
                }
            }
            let x = self.win.rect.left + (r.left * self.scale) as i32;
            let y = self.win.rect.top + (r.bottom * self.scale) as i32 + (4.0 * self.scale) as i32;
            let _ = SetForegroundWindow(self.hwnd);
            let c = crate::menu::track(menu, TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON, x, y, self.hwnd);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            c
        };
        if let Some((_, what, _)) = cmd.checked_sub(1).and_then(|i| ITEMS.get(i)) {
            run_system(what);
        }
    }

    /// Menu do botão de energia.
    fn power_menu(&mut self, r: D2D_RECT_F) {
        const ITEMS: [(&str, &str, char); 5] = [
            ("Desligar", "desligar", '\u{E7E8}'),
            ("Reiniciar", "reiniciar", '\u{E777}'),
            ("Suspender", "suspender", '\u{E708}'),
            ("Bloquear", "bloquear", '\u{E72E}'),
            ("Sair da conta", "sair", '\u{F3B1}'),
        ];
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for (i, (label, _, icon)) in ITEMS.iter().enumerate() {
                if i == 3 {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
                let _ = AppendMenuW(menu, MF_STRING, i + 1, &crate::text::tw(label));
                crate::menu::set_icon(menu, i + 1, *icon);
            }
            let x = self.win.rect.left + (r.left * self.scale) as i32;
            let y = self.win.rect.top + (r.bottom * self.scale) as i32 + (4.0 * self.scale) as i32;
            let _ = SetForegroundWindow(self.hwnd);
            let c = crate::menu::track(menu, TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RIGHTBUTTON, x, y, self.hwnd);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            c
        };
        if let Some((_, what, _)) = cmd.checked_sub(1).and_then(|i| ITEMS.get(i)) {
            run_system(what);
        }
    }

    fn menu(&mut self, settings: &mut Settings, over: Option<Item>) -> Request {
        const C_PREFS: usize = 58;
        const C_STATS: usize = 1;
        const C_DATE: usize = 2;
        const C_TASKMGR: usize = 3;
        const C_OFF: usize = 9;
        const C_FLOAT: usize = 4;
        const C_AI: usize = 5;
        const C_AI_CLAUDE: usize = 6;
        const C_AI_GEMINI: usize = 72;
        const C_AI_CHATGPT: usize = 73;
        const C_HOOKS: usize = 7;
        const C_KEY: usize = 20; // 20..=23
        const C_START: usize = 24;
        const C_IMAGES: usize = 25;
        const C_SHELF: usize = 26;
        const C_ALTTAB: usize = 27;
        const C_TILE: usize = 28;
        const C_RULE: usize = 29;
        const C_RULES_CLEAR: usize = 30;
        const C_TASKVIEW: usize = 31;
        const C_MINDOCK: usize = 32;
        const C_AI_N: usize = 40; // 40 + quantidade (1..=5)
        const C_MIC: usize = 50; // 50..=53 (última = desligada)
        const C_GAME: usize = 55;
        const C_FPS: usize = 56;
        const C_BROWSER: usize = 57;
        const C_FPS_PERM: usize = 69;
        const C_PHONE: usize = 68;
        const C_DEV: usize = 70;
        const C_INFO_LEFT: usize = 71;
        const C_ITEM: usize = 80; // 80 + posição em Item::TOGGLES
        const C_MODE: usize = 100; // 100..=102
        const C_HIDE: usize = 110;
        const C_ITEMS_RESET: usize = 111;
        const C_UPDATE: usize = 112;
        // Janela da frente (antes do menu roubar o foco), para a regra de posição.
        let fg = unsafe { GetForegroundWindow() };
        let fg_app = (!fg.is_invalid() && crate::apps::is_app_window(fg, std::process::id())).then(|| crate::rules::app_key(fg)).flatten();
        let cmd = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return Request::None };
            if let Some(v) = &self.new_version {
                let _ = AppendMenuW(menu, MF_STRING, C_UPDATE, &HSTRING::from(crate::text::trf("Baixar a versão {}", v)));
                crate::menu::set_icon(menu, C_UPDATE, '\u{E896}');
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            }
            let _ = AppendMenuW(menu, MF_STRING, C_PREFS, &crate::text::tw("Configurações do VitralNT\tCtrl+Alt+Shift+S"));
            crate::menu::set_icon(menu, C_PREFS, '\u{E713}');
            let _ = AppendMenuW(menu, MF_STRING, C_PHONE, &crate::text::tw("Conectar o celular (QR Code)…"));
            crate::menu::set_icon(menu, C_PHONE, '\u{E8EA}');
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            if let Some(i) = over.filter(|i| Item::TOGGLES.contains(i)) {
                let _ = AppendMenuW(menu, MF_STRING, C_HIDE, &HSTRING::from(crate::text::trf("Esconder: {}", &vitral_core::i18n::tr(i.label()))));
                crate::menu::set_icon(menu, C_HIDE, '\u{ED1A}');
            }
            if let Ok(sub) = CreatePopupMenu() {
                for (k, i) in Item::TOGGLES.iter().enumerate() {
                    let f = if self.hidden.contains(i) { MF_STRING } else { MF_STRING | MF_CHECKED };
                    let _ = AppendMenuW(sub, f, C_ITEM + k, &crate::text::tw(i.label()));
                }
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(sub, MF_STRING, C_ITEMS_RESET, &crate::text::tw("Voltar aos itens e à ordem de fábrica"));
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw("Itens da barra (arraste para mudar a ordem)"));
            }
            if let Ok(sub) = CreatePopupMenu() {
                for (k, m) in BarMode::ALL.iter().enumerate() {
                    let f = if *m == self.mode { MF_STRING | MF_CHECKED | MENU_ITEM_FLAGS(MFT_RADIOCHECK.0) } else { MF_STRING };
                    let _ = AppendMenuW(sub, f, C_MODE + k, &crate::text::tw(m.label()));
                }
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw("Espaço na tela"));
            }
            let _ = AppendMenuW(menu, if self.stats_on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_STATS, &crate::text::tw("Mostrar uso de CPU, memória e rede"));
            let _ = AppendMenuW(menu, if self.dev_on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_DEV, &crate::text::tw("Mostrar servidores locais (localhost)"));
            let _ = AppendMenuW(menu, if self.floating { MF_STRING | MF_CHECKED } else { MF_STRING }, C_FLOAT, &crate::text::tw("Ícones soltos (sem faixa inteira)"));
            let _ = AppendMenuW(menu, if self.info_left { MF_STRING | MF_CHECKED } else { MF_STRING }, C_INFO_LEFT, &crate::text::tw("Informações do lado esquerdo"));
            let _ = AppendMenuW(menu, if self.ai_on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_AI, &crate::text::tw("Mostrar o uso das IAs (ChatGPT, Claude, Gemini, Antigravity)"));
            if self.ai_on {
                let _ = AppendMenuW(menu, if self.ai_claude { MF_STRING | MF_CHECKED } else { MF_STRING }, C_AI_CLAUDE, &crate::text::tw("Consultar o uso do Claude na internet (com o login do Claude Code)"));
                let _ = AppendMenuW(menu, if self.ai_gemini { MF_STRING | MF_CHECKED } else { MF_STRING }, C_AI_GEMINI, &crate::text::tw("Consultar o uso do Gemini/Antigravity na internet (com o Antigravity CLI)"));
                let _ = AppendMenuW(menu, if self.ai_chatgpt { MF_STRING | MF_CHECKED } else { MF_STRING }, C_AI_CHATGPT, &crate::text::tw("Consultar o uso do ChatGPT na hora (com o Codex CLI)"));
                if let Ok(sub) = CreatePopupMenu() {
                    for n in [1usize, 2, 3, 4] {
                        let f = if n == self.ai_count.min(4) { MF_STRING | MF_CHECKED } else { MF_STRING };
                        let t = if n == 1 { "1 IA (a que acaba antes)".to_string() } else { format!("{n} IAs") };
                        let _ = AppendMenuW(sub, f, C_AI_N + n, &crate::text::tw(&t));
                    }
                    let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw("IAs na barra"));
                }
            }
            if vitral_productivity::agenthooks::claude_present() {
                let on = vitral_productivity::agenthooks::claude_installed();
                let _ = AppendMenuW(menu, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_HOOKS, &crate::text::tw("Avisos do Claude Code na ilha"));
            }
            if !self.search_key.is_empty() || settings.get_bool("busca_rapida", true) {
                if let Ok(sub) = CreatePopupMenu() {
                    for (i, (_, name)) in crate::app::SEARCH_KEYS.iter().enumerate() {
                        let f = if *name == self.search_key { MF_STRING | MF_CHECKED } else { MF_STRING };
                        let _ = AppendMenuW(sub, f, C_KEY + i, &HSTRING::from(crate::text::trf("Atalho: {}", &vitral_core::i18n::tr(name))));
                    }
                    let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                    let on = settings.get_bool("iniciar_do_vitral", true);
                    let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_START, &crate::text::tw("Botão Iniciar abre o menu do VitralNT"));
                    let on = settings.get_bool("historico_imagens", true);
                    let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_IMAGES, &crate::text::tw("Guardar imagens copiadas no histórico"));
                    let _ = AppendMenuW(sub, MF_STRING, C_SHELF, &crate::text::tw("Esvaziar a prateleira de arquivos"));
                    let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw("Busca rápida"));
                }
            }
            if let Ok(sub) = CreatePopupMenu() {
                let on = settings.get_bool("alt_tab_vitral", true);
                let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_ALTTAB, &crate::text::tw("Alt+Tab do VitralNT (miniaturas ao vivo)"));
                let on = settings.get_bool("janelas_teclado", true);
                let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_TILE, &crate::text::tw("Atalhos Win+Alt: organizar janelas e F1–F9 para ir às áreas"));
                let on = settings.get_bool("minimizar_no_dock", true);
                let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_MINDOCK, &crate::text::tw("Minimizar voando para o ícone do dock"));
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                if let Some((key, name)) = &fg_app {
                    let on = self.rule_keys.contains(key);
                    let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_RULE, &HSTRING::from(crate::text::trf("Sempre abrir “{}” neste lugar", &name)));
                }
                if !self.rule_keys.is_empty() {
                    let _ = AppendMenuW(sub, MF_STRING, C_RULES_CLEAR, &crate::text::tw(&format!("Apagar as regras de posição ({})", self.rule_keys.len())));
                }
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(sub, MF_STRING, C_TASKVIEW, &crate::text::tw("Criar ou dar nome às áreas de trabalho (Win+Tab)"));
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw("Janelas"));
            }
            if let Ok(sub) = CreatePopupMenu() {
                let on = settings.get_bool("modo_jogo", true);
                let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_GAME, &crate::text::tw("Modo jogo: esconder e pausar tudo em tela cheia"));
                let on = settings.get_bool("faixa_fps", false);
                let _ = AppendMenuW(sub, if on { MF_STRING | MF_CHECKED } else { MF_STRING }, C_FPS, &crate::text::tw("Faixa de FPS, CPU e GPU nos jogos (Ctrl+Alt+Shift+F)"));
                if !vitral_system::fps::allowed() {
                    let label = if settings.get_bool("fps_permissao_pedida", false) {
                        w!("Permitir medir o FPS (já pedido: saia e entre no Windows)")
                    } else {
                        w!("Permitir medir o FPS… (pede confirmação de administrador uma vez)")
                    };
                    let _ = AppendMenuW(sub, MF_STRING, C_FPS_PERM, label);
                }
                let _ = AppendMenuW(sub, MF_STRING, C_BROWSER, &crate::text::tw("Abrir o navegador rápido (Ctrl+Alt+Shift+B)"));
                let _ = AppendMenuW(sub, MF_SEPARATOR, 0, PCWSTR::null());
                let cur = settings.get("tecla_microfone").unwrap_or(crate::app::MIC_KEYS[0].2).to_string();
                for (i, (_, _, name)) in crate::app::MIC_KEYS.iter().enumerate() {
                    let f = if cur == *name { MF_STRING | MF_CHECKED } else { MF_STRING };
                    let _ = AppendMenuW(sub, f, C_MIC + i, &HSTRING::from(crate::text::trf("Tecla do microfone: {}", &vitral_core::i18n::tr(name))));
                }
                let off = !crate::app::MIC_KEYS.iter().any(|k| k.2 == cur);
                let _ = AppendMenuW(sub, if off { MF_STRING | MF_CHECKED } else { MF_STRING }, C_MIC + 3, &crate::text::tw("Tecla do microfone: desligada"));
                let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &crate::text::tw("Jogos e microfone"));
            }
            let _ = AppendMenuW(menu, MF_STRING, C_DATE, &crate::text::tw("Ajustar data e hora…"));
            crate::menu::set_icon(menu, C_DATE, '\u{E787}');
            let _ = AppendMenuW(menu, MF_STRING, C_TASKMGR, &crate::text::tw("Gerenciador de Tarefas"));
            crate::menu::set_icon(menu, C_TASKMGR, '\u{E9D9}');
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, C_OFF, &crate::text::tw("Desligar a barra superior"));
            crate::menu::set_icon(menu, C_OFF, '\u{E7E8}');
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let _ = SetForegroundWindow(self.hwnd);
            let c = crate::menu::track(menu, TPM_RIGHTBUTTON, p.x, self.win.rect.bottom, self.hwnd);
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            c
        };
        match cmd {
            C_UPDATE => open_uri(crate::updates::PAGE),
            C_HIDE => {
                if let Some(i) = over {
                    i.toggle(settings);
                    let _ = settings.save();
                    self.read_items(settings);
                }
            }
            C_ITEMS_RESET => {
                settings.set(Item::HIDDEN, "");
                settings.set(Item::ORDER, "");
                let _ = settings.save();
                self.read_items(settings);
            }
            n if (C_ITEM..C_ITEM + Item::TOGGLES.len()).contains(&n) => {
                Item::TOGGLES[n - C_ITEM].toggle(settings);
                let _ = settings.save();
                self.read_items(settings);
            }
            n if (C_MODE..C_MODE + BarMode::ALL.len()).contains(&n) => {
                let m = BarMode::ALL[n - C_MODE];
                settings.set(BarMode::KEY, m.key());
                let _ = settings.save();
                self.set_mode(m);
            }
            C_PREFS => return Request::Preferences,
            C_PHONE => return Request::Phone,
            C_STATS => {
                self.stats_on = !self.stats_on;
                settings.set_bool("barra_cpu_memoria", self.stats_on);
                let _ = settings.save();
                self.cpu = CpuMeter::default();
                self.cpu.sample();
                self.cpu_pct = Some(0.0);
                self.mem_pct = vitral_system::stats::memory_percent();
                self.netm = Default::default();
                self.netm.sample();
                self.net_speed = None;
            }
            C_INFO_LEFT => {
                self.info_left = !self.info_left;
                settings.set_bool("barra_info_esquerda", self.info_left);
                let _ = settings.save();
                self.dirty = true;
            }
            C_DEV => {
                self.dev_on = !self.dev_on;
                settings.set_bool("barra_servidores", self.dev_on);
                let _ = settings.save();
                if self.dev_on {
                    self.dev_at = None;
                    self.refresh_dev();
                } else {
                    self.dev.lock().unwrap().clear();
                    if self.panel.as_ref().is_some_and(|p| p.kind == PanelKind::Dev) {
                        fade_panel(self.panel.take());
                    }
                }
            }
            C_FLOAT => {
                self.floating = !self.floating;
                settings.set_bool("barra_flutuante", self.floating);
                let _ = settings.save();
                self.win.params.corner_radius = if self.floating { PILL_RADIUS } else { 0.0 };
                self.pills.clear();
                self.win.bg_dirty = true;
            }
            C_AI => {
                self.ai_on = !self.ai_on;
                settings.set_bool("uso_ias", self.ai_on);
                let _ = settings.save();
                if self.ai_on {
                    self.ai_at = None;
                    self.refresh_ai();
                } else {
                    self.ai.lock().unwrap().clear();
                }
            }
            n if (C_AI_N + 1..=C_AI_N + 5).contains(&n) => {
                self.ai_count = n - C_AI_N;
                settings.set("ias_barra", &self.ai_count.to_string());
                let _ = settings.save();
            }
            C_AI_CHATGPT => {
                self.ai_chatgpt = !self.ai_chatgpt;
                settings.set_bool("uso_chatgpt_online", self.ai_chatgpt);
                let _ = settings.save();
                self.ai_at = None;
                self.refresh_ai();
            }
            C_AI_GEMINI => {
                self.ai_gemini = !self.ai_gemini;
                settings.set_bool("uso_gemini_online", self.ai_gemini);
                let _ = settings.save();
                self.ai_at = None;
                self.refresh_ai();
            }
            C_AI_CLAUDE => {
                self.ai_claude = !self.ai_claude;
                settings.set_bool("uso_claude_online", self.ai_claude);
                let _ = settings.save();
                self.ai_at = None;
                self.refresh_ai();
            }
            C_HOOKS => {
                let on = !vitral_productivity::agenthooks::claude_installed();
                let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                match vitral_productivity::agenthooks::set_claude(&exe, on) {
                    Ok(()) => log::info!("avisos do Claude Code {}", if on { "ligados" } else { "desligados" }),
                    Err(e) => {
                        log::warn!("avisos do Claude Code: {e}");
                        let msg = HSTRING::from(format!("Não deu para mudar os avisos do Claude Code:\n{e}"));
                        unsafe {
                            let _ = MessageBoxW(Some(self.hwnd), &msg, w!("VitralNT"), MB_OK | MB_ICONWARNING);
                        }
                    }
                }
            }
            k if (C_KEY..C_KEY + 4).contains(&k) => {
                settings.set("atalho_busca", crate::app::SEARCH_KEYS[k - C_KEY].1);
                let _ = settings.save();
                return Request::SearchKey;
            }
            C_START | C_IMAGES => {
                let key = if cmd == C_START { "iniciar_do_vitral" } else { "historico_imagens" };
                let on = !settings.get_bool(key, true);
                settings.set_bool(key, on);
                let _ = settings.save();
            }
            C_SHELF => return Request::ClearShelf,
            m if (C_MIC..=C_MIC + 3).contains(&m) => {
                let v = crate::app::MIC_KEYS.get(m - C_MIC).map_or("desligada", |k| k.2);
                settings.set("tecla_microfone", v);
                let _ = settings.save();
                return Request::GameKeys;
            }
            C_GAME | C_FPS => {
                let (key, def) = if cmd == C_GAME { ("modo_jogo", true) } else { ("faixa_fps", false) };
                let on = !settings.get_bool(key, def);
                settings.set_bool(key, on);
                let _ = settings.save();
                return Request::GameKeys;
            }
            C_BROWSER => return Request::Browser,
            C_FPS_PERM => {
                if vitral_system::fps::request_permission() {
                    settings.set_bool("fps_permissao_pedida", true);
                    let _ = settings.save();
                    log::info!("fps: permissão pedida ao Windows");
                    unsafe {
                        let _ = MessageBoxW(
                            Some(self.hwnd),
                            w!("Pronto. Para o FPS aparecer, saia da sua conta do Windows e entre de novo (ou reinicie o computador) uma vez."),
                            w!("VitralNT"),
                            MB_OK | MB_ICONINFORMATION,
                        );
                    }
                }
            }
            C_RULE => return Request::RuleToggle(fg),
            C_RULES_CLEAR => return Request::ClearRules,
            C_TASKVIEW => vitral_shell::vdesk::open_task_view(),
            C_ALTTAB | C_TILE | C_MINDOCK => {
                let key = match cmd {
                    C_ALTTAB => "alt_tab_vitral",
                    C_TILE => "janelas_teclado",
                    _ => "minimizar_no_dock",
                };
                let on = !settings.get_bool(key, true);
                settings.set_bool(key, on);
                let _ = settings.save();
                return Request::WindowKeys;
            }
            C_DATE => open_uri("ms-settings:dateandtime"),
            C_TASKMGR => open_uri("taskmgr.exe"),
            C_OFF => return Request::TurnOff,
            _ => {}
        }
        self.dirty = true;
        Request::None
    }

    /// Mensagens da janela do painel aberto.
    pub fn handle_panel(
        &mut self,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
        volume: Option<&vitral_system::volume::VolumeWatcher>,
        mut prod: Option<&mut Prod>,
        settings: &mut Settings,
    ) -> (Option<LRESULT>, Request) {
        let mut req = Request::None;
        let Some(p) = self.panel.as_mut() else { return (None, req) };
        let s = p.win.scale;
        let pt = ((lp.0 & 0xffff) as i16 as f32 / s, ((lp.0 >> 16) & 0xffff) as i16 as f32 / s);
        let hit = |p: &Panel, x: f32, y: f32| p.hits.iter().find(|(_, r)| inside(r, x, y)).copied();
        let done = Some(LRESULT(0));
        match msg {
            WM_ACTIVATE => {
                // Clicou fora: fecha (menos logo ao abrir, quando o foco ainda está chegando).
                if (wp.0 & 0xffff) as u32 == WA_INACTIVE && p.opened.elapsed() > Duration::from_millis(150) {
                    if let Some(pr) = prod.as_deref_mut() {
                        close_note(p, pr);
                    }
                    fade_panel(self.panel.take());
        crate::app::schedule_trim();
                    self.dirty = true;
                }
                (done, req)
            }
            WM_KEYDOWN => {
                let vk = wp.0 as u16;
                if vk == 0x1B {
                    if p.setup {
                        p.setup = false;
                        p.focus_edit = None;
                        self.weather_on = settings.get_bool("clima", true);
                    } else if p.note_open.is_some() {
                        if let Some(pr) = prod.as_deref_mut() {
                            close_note(p, pr);
                        }
                    } else if p.in_list() {
                        p.leave_list();
                    } else {
                        fade_panel(self.panel.take());
        crate::app::schedule_trim();
                        self.dirty = true;
                        return (done, req);
                    }
                    p.dirty = true;
                    return (done, req);
                }
                if p.focus_edit.is_none() {
                    if let Some(act) = key_nav(p, vk) {
                        p.dirty = true;
                        if let Some(c) = act {
                            // Enter/Espaço: aperta o item como um clique do mouse no meio dele.
                            let s = p.win.scale;
                            let lp = LPARAM(((((c.1 * s) as i32 & 0xffff) << 16) | ((c.0 * s) as i32 & 0xffff)) as isize);
                            let _ = self.handle_panel(WM_LBUTTONDOWN, WPARAM(0), lp, volume, prod.as_deref_mut(), settings);
                            if self.panel.as_ref().is_some_and(|p| p.drag.is_none()) {
                                return self.handle_panel(WM_LBUTTONUP, WPARAM(0), lp, volume, prod, settings);
                            }
                            if let Some(p) = self.panel.as_mut() {
                                p.drag = None;
                            }
                        }
                        return (done, req);
                    }
                    // Barras com o foco: +/- e PageUp/PageDown mudam 5%.
                    let step = match vk {
                        0xBB | 0x6B | 0x21 => 0.05,
                        0xBD | 0x6D | 0x22 => -0.05,
                        _ => 0.0,
                    };
                    if step != 0.0 {
                        let cur = match p.kfocus {
                            Some(h @ PHit::Volume) => volume.and_then(|v| v.get()).map(|(l, _)| (h, l)),
                            Some(h @ PHit::Brightness) => self.brightness.map(|b| (h, b as f32 / 100.0)),
                            Some(h @ PHit::AppVol(i)) => p.audio.apps.get(i as usize).map(|(a, _)| (h, a.volume)),
                            Some(h @ PHit::MicVol) => p.audio.mic.map(|(v, _)| (h, v)),
                            _ => None,
                        };
                        if let Some((h, level)) = cur {
                            p.audio.remember(volume);
                            apply_slider(h, (level + step).clamp(0.0, 1.0), volume, self.hmon, &mut self.brightness, p);
                            p.dirty = true;
                            return (done, req);
                        }
                    }
                }
                let Some(i) = p.focus_edit else { return (None, req) };
                if vk == 0x0D && p.in_list() {
                    connect_picked(p, self.notify);
                    p.dirty = true;
                    return (done, req);
                }
                match p.edits[i].key(vk, p.win.hwnd) {
                    KeyResult::Enter => req = submit(p, i, prod.as_deref_mut(), settings, &mut self.weather_on),
                    KeyResult::Changed => sync_note(p, prod.as_deref_mut()),
                    KeyResult::Moved => {}
                    KeyResult::Ignored => return (None, req),
                }
                p.dirty = true;
                (done, req)
            }
            WM_CHAR => {
                let Some(i) = p.focus_edit else { return (None, req) };
                let u = wp.0 as u16;
                if (0xD800..0xDC00).contains(&u) {
                    p.surrogate = Some(u);
                    return (done, req);
                }
                let ch = if (0xDC00..0xE000).contains(&u) {
                    p.surrogate.take().and_then(|hi| char::decode_utf16([hi, u]).next()).and_then(|r| r.ok())
                } else {
                    char::from_u32(u as u32)
                };
                if let Some(ch) = ch {
                    if p.edits[i].char(ch) {
                        sync_note(p, prod.as_deref_mut());
                        p.dirty = true;
                    }
                }
                (done, req)
            }
            WM_MOUSEMOVE => {
                p.mouse = Some(pt);
                if let Some(d) = p.drag {
                    let r = p.hits.iter().find(|(h, _)| *h == d).map(|(_, r)| *r);
                    if let Some(r) = r {
                        let v = slider_value(&r, pt);
                        apply_slider(d, v, volume, self.hmon, &mut self.brightness, p);
                    }
                }
                p.dirty = true;
                (done, req)
            }
            WM_LBUTTONDOWN => {
                if let Some((h @ (PHit::Volume | PHit::Brightness | PHit::AppVol(_) | PHit::MicVol), r)) = hit(p, pt.0, pt.1) {
                    if !matches!(h, PHit::Brightness | PHit::MicVol) {
                        p.audio.remember(volume);
                    }
                    p.drag = Some(h);
                    unsafe {
                        SetCapture(p.win.hwnd);
                    }
                    let v = slider_value(&r, pt);
                    apply_slider(h, v, volume, self.hmon, &mut self.brightness, p);
                    p.dirty = true;
                }
                // Caixa de texto: põe o cursor onde clicou.
                if let Some((PHit::Field(i), _)) = hit(p, pt.0, pt.1) {
                    let shift = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10) } < 0;
                    let i = i as usize;
                    if let Some(e) = p.edits.get_mut(i) {
                        e.click(pt.0 * s, pt.1 * s, shift, &self.dwrite, &p.win.fonts.body, s);
                        p.focus_edit = Some(i);
                        p.dirty = true;
                    }
                }
                (done, req)
            }
            WM_LBUTTONUP => {
                if p.drag.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    return (done, req);
                }
                let mut close = false;
                let mut reopen_cal = false;
                let h = hit(p, pt.0, pt.1).map(|(h, _)| h);
                match h {
                    Some(PHit::Bluetooth) => {
                        let data = p.data.clone();
                        let cur = data.lock().unwrap().radios.and_then(|r| r.bluetooth);
                        if let Some(on) = cur {
                            let notify = self.notify.0 as isize;
                            std::thread::spawn(move || {
                                let out = vitral_system::radios::set_bluetooth(!on);
                                log::info!("bluetooth: {} → {out:?}", if on { "desligar" } else { "ligar" });
                                let r = vitral_system::radios::query();
                                {
                                    let mut d = data.lock().unwrap();
                                    d.radios = Some(r);
                                    d.bt_denied = out == vitral_system::radios::Outcome::Denied;
                                    // Bloqueado: o botão do próprio Windows funciona.
                                    d.open_bt_settings = d.bt_denied;
                                }
                                unsafe {
                                    let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PANEL_DATA, WPARAM(0), LPARAM(0));
                                }
                            });
                        }
                    }
                    Some(PHit::Wifi) => {
                        let wifi = h == Some(PHit::Wifi);
                        let data = p.data.clone();
                        let cur = data.lock().unwrap().radios.and_then(|r| if wifi { r.wifi } else { r.bluetooth });
                        if let Some(on) = cur {
                            // Mostra na hora; confirma quando o Windows terminar.
                            if let Some(r) = data.lock().unwrap().radios.as_mut() {
                                if wifi { r.wifi = Some(!on) } else { r.bluetooth = Some(!on) }
                            }
                            let notify = self.notify.0 as isize;
                            std::thread::spawn(move || {
                                vitral_system::radios::set(wifi, !on);
                                let r = vitral_system::radios::query();
                                data.lock().unwrap().radios = Some(r);
                                unsafe {
                                    let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PANEL_DATA, WPARAM(0), LPARAM(0));
                                }
                            });
                        }
                    }
                    Some(PHit::Mute) => {
                        if let Some(v) = volume {
                            if let Some((_, m)) = v.get() {
                                v.set_mute(!m);
                            }
                        }
                    }
                    Some(PHit::Input(i)) => {
                        if let Some(o) = p.audio.inputs.get(i as usize) {
                            if !o.default {
                                let ok = vitral_system::audio::set_default(&o.id);
                                log::info!("som: entrada trocada para {} ({})", o.name, if ok { "ok" } else { "falhou" });
                            }
                        }
                        p.audio.loaded = None;
                    }
                    Some(PHit::Profile(i)) => {
                        let i = i as usize;
                        match p.audio.profiles.get(i).cloned().flatten() {
                            Some(snap) => {
                                p.audio.remember(volume);
                                snap.apply(volume);
                                log::info!("som: perfil {} aplicado", i + 1);
                            }
                            None => {
                                p.audio.profiles[i] = Some(crate::audioprof::Snap::now(volume.and_then(|v| v.get())));
                                crate::audioprof::save(&p.audio.profiles);
                                log::info!("som: perfil {} guardado", i + 1);
                            }
                        }
                        p.audio.loaded = None;
                    }
                    Some(PHit::AudioRestore) => {
                        if let Some(snap) = p.audio.before.take() {
                            snap.apply(volume);
                            log::info!("som: volumes restaurados");
                        }
                        p.audio.loaded = None;
                    }
                    Some(PHit::Output(i)) => {
                        p.audio.remember(volume);
                        if let Some(o) = p.audio.outputs.get(i as usize) {
                            if !o.default {
                                let ok = vitral_system::audio::set_default(&o.id);
                                log::info!("som: saída trocada para {} ({})", o.name, if ok { "ok" } else { "falhou" });
                            }
                        }
                        p.audio.loaded = None;
                    }
                    Some(PHit::AppMute(i)) => {
                        p.audio.remember(volume);
                        if let Some((a, _)) = p.audio.apps.get_mut(i as usize) {
                            a.muted = !a.muted;
                            vitral_system::audio::set_app(&a.key, None, Some(a.muted));
                        }
                    }
                    Some(PHit::AiPin(i)) => {
                        if let Some(k) = p.ai_keys.get(i as usize).cloned() {
                            if let Some(pos) = self.ai_pinned.iter().position(|x| *x == k) {
                                self.ai_pinned.remove(pos);
                            } else {
                                self.ai_pinned.push(k);
                            }
                            save_list(settings, "ias_fixadas", &self.ai_pinned);
                        }
                    }
                    Some(PHit::AiHide(i)) => {
                        if let Some(k) = p.ai_keys.get(i as usize).cloned() {
                            self.ai_pinned.retain(|x| *x != k);
                            self.ai_hidden.push(k);
                            save_list(settings, "ias_fixadas", &self.ai_pinned);
                            save_list(settings, "ias_ocultas", &self.ai_hidden);
                        }
                    }
                    Some(PHit::AiConnect(which)) => {
                        use vitral_productivity::aiusage::{self, GEMINI, Status};
                        let provider = if which == 1 { GEMINI } else { "Claude" };
                        let st = self.ai.lock().unwrap().iter().find(|u| u.provider == provider).map(|u| u.status);
                        let dir = aiusage::home_dir().map(|d| HSTRING::from(d.as_os_str())).unwrap_or_default();
                        // Abre o programa oficial numa janela, para a pessoa entrar (o Vitral nunca mexe no login).
                        let open_cli = |cli: &std::path::Path| unsafe {
                            ShellExecuteW(None, w!("open"), &HSTRING::from(cli.as_os_str()), None, &dir, SW_SHOWNORMAL);
                        };
                        match (which, st) {
                            (0, Some(Status::NeedsPermission)) => {
                                self.ai_claude = true;
                                settings.set_bool("uso_claude_online", true);
                                log::info!("ias: consulta do Claude ligada pelo painel");
                            }
                            (1, Some(Status::NeedsPermission)) => {
                                self.ai_gemini = true;
                                settings.set_bool("uso_gemini_online", true);
                                log::info!("ias: consulta do Antigravity ligada pelo painel");
                            }
                            // O uso do chat só aparece na página de uso do próprio ChatGPT.
                            (2, _) => open_uri("https://chatgpt.com/#settings/Usage"),
                            // O uso do app do Gemini só aparece no próprio app (Configurações → Limites de uso).
                            (3, _) => open_uri("https://gemini.google.com/app"),
                            (1, Some(Status::Unsupported)) => open_uri("https://antigravity.google/docs/getting-started"),
                            (1, _) => match aiusage::agy_cli() {
                                Some(cli) => {
                                    log::info!("ias: abrindo o Antigravity CLI para entrar");
                                    open_cli(&cli);
                                }
                                None => open_uri("https://antigravity.google/docs/getting-started"),
                            },
                            _ => match aiusage::claude_cli() {
                                Some(cli) => {
                                    log::info!("ias: abrindo o Claude Code para renovar o login");
                                    open_cli(&cli);
                                }
                                None => open_uri("https://claude.com/claude-code"),
                            },
                        }
                        let _ = settings.save();
                        self.ai_at = None;
                    }
                    Some(PHit::AiUnhide) => {
                        self.ai_hidden.clear();
                        save_list(settings, "ias_ocultas", &self.ai_hidden);
                    }
                    Some(PHit::SoundSettings) => {
                        open_uri("ms-settings:sound");
                        close = true;
                    }
                    Some(PHit::Mixer) => {
                        open_uri("ms-settings:apps-volume");
                        close = true;
                    }
                    Some(PHit::Networks) => {
                        p.enter_list(TAB_NETWORKS);
                        load_list(p, self.notify, true);
                    }
                    Some(PHit::Devices) => {
                        p.enter_list(TAB_DEVICES);
                        load_list(p, self.notify, true);
                    }
                    Some(PHit::ListRefresh) => load_list(p, self.notify, true),
                    Some(PHit::ListBack) => p.leave_list(),
                    Some(PHit::NetRow(i)) => {
                        let raw = p.network(i as usize).map(|n| (n.raw.clone(), n.profile.is_none() && n.takes_password() && !n.connected));
                        if let Some((raw, ask)) = raw {
                            let same = p.pick.as_ref() == Some(&raw);
                            p.pick = (!same).then_some(raw);
                            p.edits[0].take();
                            p.focus_edit = (!same && ask).then_some(0);
                            p.data.lock().unwrap().note = None;
                        }
                    }
                    Some(PHit::NetGo) => connect_picked(p, self.notify),
                    Some(PHit::DeviceGo(i)) => connect_device(p, i as usize, self.notify),
                    Some(PHit::WinNetworks) => {
                        open_uri("ms-availablenetworks:");
                        close = true;
                    }
                    Some(PHit::Location) => {
                        open_uri("ms-settings:privacy-location");
                        close = true;
                    }
                    Some(PHit::MicMute) => {
                        if let Some((muted, name)) = vitral_system::mic::toggle() {
                            log::info!("microfone {}: {name}", if muted { "mudo" } else { "ligado" });
                            if let Some(m) = &mut p.audio.mic {
                                m.1 = muted;
                            }
                            req = Request::MicMuted(muted);
                        }
                    }
                    Some(PHit::Cast) => {
                        vitral_shell::vdesk::open_cast();
                        close = true;
                    }
                    Some(PHit::Airplane) => {
                        open_uri("ms-settings:network-airplanemode");
                        close = true;
                    }
                    Some(PHit::Hotspot) => {
                        open_uri("ms-settings:network-mobilehotspot");
                        close = true;
                    }
                    Some(PHit::Vpn) => {
                        open_uri("ms-settings:network-vpn");
                        close = true;
                    }
                    Some(PHit::PowerSettings) => {
                        open_uri("ms-settings:powersleep");
                        close = true;
                    }
                    Some(PHit::BtSettings) => {
                        open_uri("ms-settings:bluetooth");
                        close = true;
                    }
                    Some(PHit::Settings) => {
                        open_uri("ms-settings:network");
                        close = true;
                    }
                    Some(PHit::Power) => {
                        open_uri("ms-settings:batterysaver");
                        close = true;
                    }
                    Some(PHit::WinSettings) => {
                        open_uri("ms-settings:");
                        close = true;
                    }
                    Some(PHit::CalWide) => {
                        self.cal_wide = !self.cal_wide;
                        settings.set_bool("calendario_amplo", self.cal_wide);
                        let _ = settings.save();
                        close = true;
                        reopen_cal = true;
                    }
                    Some(PHit::PrevMonth) => p.month -= 1,
                    Some(PHit::NextMonth) => p.month += 1,
                    Some(PHit::Today) => {
                        p.month = 0;
                        p.day = None;
                    }
                    Some(PHit::Day(d)) => p.day = Some(d),
                    Some(PHit::AgendaSetup) => {
                        p.setup = true;
                        if p.edits.len() >= 2 {
                            p.edits[prodpanel::F_ICS].set(settings.get("agenda_ics").unwrap_or(""));
                            p.edits[prodpanel::F_CITY].set(settings.get("clima_cidade").unwrap_or(""));
                        }
                        p.focus_edit = Some(prodpanel::F_ICS);
                    }
                    Some(PHit::WeatherSetup) => {
                        p.setup = true;
                        if p.edits.len() >= 2 {
                            p.edits[prodpanel::F_ICS].set(settings.get("agenda_ics").unwrap_or(""));
                            p.edits[prodpanel::F_CITY].set(settings.get("clima_cidade").unwrap_or(""));
                        }
                        p.focus_edit = Some(prodpanel::F_CITY);
                    }
                    Some(PHit::SetupSave) => req = submit(p, prodpanel::F_ICS, prod.as_deref_mut(), settings, &mut self.weather_on),
                    Some(PHit::SetupCancel) => {
                        p.setup = false;
                        p.focus_edit = None;
                        self.weather_on = settings.get_bool("clima", true);
                    }
                    Some(PHit::WeatherToggle) => self.weather_on = !self.weather_on,
                    Some(PHit::DevOpen(port)) => {
                        open_uri(&format!("http://localhost:{port}/"));
                        close = true;
                    }
                    Some(PHit::DevCopy(port)) => {
                        crate::textedit::copy(self.hwnd, &format!("http://localhost:{port}/"));
                        p.hint = Some("Endereço copiado".into());
                    }
                    Some(PHit::DevStop(pid)) => {
                        let ok = vitral_system::devports::stop(pid);
                        log::info!("servidor de desenvolvimento (processo {pid}) {}", if ok { "parado" } else { "não parou" });
                        self.dev.lock().unwrap().retain(|d| d.pid != pid || !ok);
                        self.dev_at = None;
                    }
                    Some(PHit::Tab(t)) => {
                        if let Some(pr) = prod.as_deref_mut() {
                            close_note(p, pr);
                        }
                        p.tab = t;
                        p.scroll = 0.0;
                        p.hint = None;
                        p.focus_edit = match t {
                            1 => Some(prodpanel::F_TASK),
                            3 => Some(prodpanel::F_REMINDER),
                            _ => None,
                        };
                    }
                    Some(h) => {
                        if let Some(pr) = prod.as_deref_mut() {
                            req = panel_action(p, h, pr, settings);
                        }
                    }
                    None => {}
                }
                if close {
                    // O calendário reabre na hora (ampliado/normal): sem animação de saída.
                    if reopen_cal { drop(self.panel.take()) } else { fade_panel(self.panel.take()) }
        crate::app::schedule_trim();
                    self.dirty = true;
                    // Reabre no próximo quadro (aqui não temos a placa de vídeo).
                    self.reopen_cal = reopen_cal;
                } else if let Some(p) = self.panel.as_mut() {
                    p.dirty = true;
                }
                self.dirty = true;
                (done, req)
            }
            WM_RBUTTONUP => {
                if let Some((PHit::Profile(i), _)) = hit(p, pt.0, pt.1) {
                    let i = i as usize;
                    p.audio.profiles[i] = Some(crate::audioprof::Snap::now(volume.and_then(|v| v.get())));
                    crate::audioprof::save(&p.audio.profiles);
                    log::info!("som: perfil {} guardado por cima", i + 1);
                    p.dirty = true;
                }
                (done, req)
            }
            WM_MOUSEWHEEL => {
                let d = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
                match p.kind {
                    PanelKind::Net | PanelKind::Control if p.in_list() => {
                        p.scroll = (p.scroll - d).clamp(0.0, p.list_len().saturating_sub(LIST_ROWS) as f32);
                        p.dirty = true;
                    }
                    PanelKind::Sound | PanelKind::Control => {
                        // Rodinha sobre um volume: sobe ou desce 2% por clique.
                        let mut c = windows::Win32::Foundation::POINT::default();
                        unsafe {
                            let _ = GetCursorPos(&mut c);
                            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(p.win.hwnd, &mut c);
                        }
                        let (x, y) = (c.x as f32 / s, c.y as f32 / s);
                        let cur = match hit(p, x, y) {
                            Some((h @ PHit::AppVol(i), _)) => p.audio.apps.get(i as usize).map(|(a, _)| (h, a.volume)),
                            Some((h @ PHit::Volume, _)) => volume.and_then(|v| v.get()).map(|(l, _)| (h, l)),
                            Some((h @ PHit::MicVol, _)) => p.audio.mic.map(|(v, _)| (h, v)),
                            _ => None,
                        };
                        if let Some((h, level)) = cur {
                            p.audio.remember(volume);
                            let v = (((level * 50.0).round() + d) / 50.0).clamp(0.0, 1.0);
                            apply_slider(h, v, volume, self.hmon, &mut self.brightness, p);
                            p.dirty = true;
                        }
                    }
                    PanelKind::Calendar if !p.setup => {
                        p.month += if d > 0.0 { -1 } else { 1 };
                        p.dirty = true;
                    }
                    PanelKind::Focus => {
                        let max = (p.content_h - 340.0).max(0.0);
                        p.scroll = (p.scroll - d * 48.0).clamp(0.0, max);
                        p.dirty = true;
                    }
                    _ => {}
                }
                (done, req)
            }
            _ => (None, req),
        }
    }

    pub fn set_volume(&mut self, v: Option<(f32, bool)>) {
        if v != self.volume {
            // Mudou de verdade (não é a primeira leitura): pulinho no ícone do som.
            if self.volume.is_some() && v.is_some() && !crate::appearance::reduced_motion() {
                let now = Instant::now();
                let running = self.icon_anim[ANIM_VOL].is_some_and(|(t, _)| now.duration_since(t).as_secs_f32() * 1000.0 < ANIM_MS[ANIM_VOL] * 0.5);
                if !running {
                    self.icon_anim[ANIM_VOL] = Some((now, 0));
                }
            }
            self.volume = v;
            self.dirty = true;
            if let Some(p) = &mut self.panel {
                p.dirty = true;
            }
        }
    }
}

/// Faz o que um item do menu do sistema ou de energia pede.
fn run_system(what: &str) {
    log::info!("menu do sistema: {what}");
    let run = |file: &str, args: &str| unsafe {
        let a = HSTRING::from(args);
        ShellExecuteW(None, w!("open"), &HSTRING::from(file), if args.is_empty() { PCWSTR::null() } else { PCWSTR(a.as_ptr()) }, PCWSTR::null(), SW_SHOWNORMAL).0 as isize > 32
    };
    match what {
        "bloquear" => unsafe {
            let _ = windows::Win32::System::Shutdown::LockWorkStation();
        },
        "sair" => {
            run("shutdown.exe", "/l");
        }
        "suspender" => unsafe {
            let _ = windows::Win32::System::Power::SetSuspendState(0, 0, 0);
        },
        "reiniciar" => {
            run("shutdown.exe", "/r /t 0");
        }
        "desligar" => {
            run("shutdown.exe", "/s /t 0");
        }
        "terminal" => {
            if !run("wt.exe", "") {
                run("powershell.exe", "");
            }
        }
        other => {
            run(other, "");
        }
    }
}

/// Itens de informação da barra (podem ficar à esquerda ou à direita).
#[derive(Clone, Copy)]
enum Info {
    Weather,
    Focus,
    Dev,
    AiLabel,
    AiChip(usize),
    Stats,
}

impl Info {
    fn hit(self) -> Hit {
        match self {
            Info::Weather => Hit::Weather,
            Info::Focus => Hit::Focus,
            Info::Dev => Hit::Dev,
            Info::AiLabel | Info::AiChip(_) => Hit::Ai,
            Info::Stats => Hit::Stats,
        }
    }
}

/// Estado dos ícones na última vez que a barra desenhou (para animar só nas mudanças).
#[derive(Clone, Copy, Default, PartialEq)]
struct IconSeen {
    started: bool,
    trash: u64,
    online: bool,
    charging: bool,
}

/// Qual animação: lixeira recebeu algo, lixeira esvaziou, Wi-Fi conectou, bateria começou a carregar.
/// Duração da troca animada do relógio (s).
const CLOCK_ROLL: f32 = 0.42;
const ANIM_TRASH: usize = 0;
const ANIM_NET: usize = 1;
const ANIM_BATTERY: usize = 2;
/// O volume mudou: o ícone do som dá um pulinho.
const ANIM_VOL: usize = 3;
const TRASH_IN: u8 = 0;
const TRASH_EMPTY: u8 = 1;
const ANIM_MS: [f32; 4] = [900.0, 1100.0, 1200.0, 380.0];

/// Fecha o painel sumindo aos poucos (o compositor anima; a janela é destruída no fim).
fn fade_panel(p: Option<Panel>) {
    if let Some(p) = p {
        crate::fadeout::push(p.win, 0.5, 0.0);
    }
}

/// Saída suave (começa rápido e assenta).
fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

/// Junta os itens da barra em grupos (cápsulas de vidro soltas).
fn bar_edges(width: f32) -> (f32, f32) {
    let half = 263.0f32.min(((width - 246.0) * 0.5).max(0.0));
    ((width * 0.5 - half - 8.0).max(0.0), width * 0.5 + half + 8.0)
}

fn group_pills(hits: &[(Hit, D2D_RECT_F)], name: D2D_RECT_F, bh: f32) -> Vec<D2D_RECT_F> {
    let group = |h: &Hit| match h {
        Hit::Start | Hit::Assistant | Hit::Desktop | Hit::Trash | Hit::Panel | Hit::Settings | Hit::PowerMenu | Hit::App | Hit::Desk(_) => 0,
        Hit::Tray(_) | Hit::More => 1,
        Hit::Clock | Hit::Weather => 3,
        Hit::Focus | Hit::Dev | Hit::Ai | Hit::Stats => 4,
        _ => 2,
    };
    let mut boxes: [Option<(f32, f32)>; 5] = [None; 5];
    let mut add = |g: usize, r: &D2D_RECT_F| {
        boxes[g] = Some(match boxes[g] {
            Some((l, rr)) => (l.min(r.left), rr.max(r.right)),
            None => (r.left, r.right),
        });
    };
    for (h, r) in hits {
        add(group(h), r);
    }
    if name.right > name.left {
        add(0, &name);
    }
    let mut out: Vec<D2D_RECT_F> = Vec::new();
    for (l, r) in boxes.into_iter().flatten() {
        let p = rect(l - 5.0, 2.0, r - l + 10.0, bh - 4.0);
        // Grupos encostados viram um só.
        match out.iter_mut().find(|q| p.left < q.right && q.left < p.right) {
            Some(q) => {
                q.left = q.left.min(p.left);
                q.right = q.right.max(p.right);
            }
            None => out.push(p),
        }
    }
    out.sort_by(|a, b| a.left.total_cmp(&b.left));
    out
}

/// Copia o texto da nota aberta para a lista (grava logo depois).
fn sync_note(p: &mut Panel, prod: Option<&mut Prod>) {
    let (Some(id), Some(pr)) = (p.note_open, prod) else { return };
    if p.kind != PanelKind::Focus || p.focus_edit != Some(prodpanel::F_NOTE) {
        return;
    }
    if let Some(n) = pr.store.notes.iter_mut().find(|n| n.id == id) {
        n.text = p.edits[prodpanel::F_NOTE].text.clone();
        pr.dirty_store = true;
    }
}

/// Fecha a nota aberta (nota vazia some).
fn close_note(p: &mut Panel, pr: &mut Prod) {
    let Some(id) = p.note_open.take() else { return };
    if pr.store.notes.iter().any(|n| n.id == id && n.text.trim().is_empty()) {
        pr.store.notes.retain(|n| n.id != id);
    }
    pr.dirty_store = true;
    if p.focus_edit == Some(prodpanel::F_NOTE) {
        p.focus_edit = None;
    }
}

/// Enter numa caixa de texto (ou o botão ao lado dela).
fn submit(p: &mut Panel, i: usize, prod: Option<&mut Prod>, settings: &mut Settings, weather_on: &mut bool) -> Request {
    match p.kind {
        PanelKind::Calendar | PanelKind::Weather => {
            let ics = p.edits[prodpanel::F_ICS].text.trim().to_string();
            let city = p.edits[prodpanel::F_CITY].text.trim().to_string();
            if city != settings.get("clima_cidade").unwrap_or("").trim() {
                // Outra cidade (ou nenhuma): procura de novo.
                for k in ["clima_lat", "clima_lon", "clima_lugar"] {
                    settings.set(k, "");
                }
            }
            if p.kind == PanelKind::Calendar {
                settings.set("agenda_ics", &ics);
            }
            settings.set("clima_cidade", &city);
            settings.set_bool("clima", *weather_on);
            let _ = settings.save();
            if let Some(pr) = prod {
                pr.reload(settings);
            }
            p.setup = false;
            p.focus_edit = None;
            log::info!("agenda e clima configurados ({} link(s) de agenda, cidade: {})", ics.split_whitespace().count(), if city.is_empty() { "automática" } else { &city });
            Request::None
        }
        PanelKind::Focus => {
            let Some(pr) = prod else { return Request::None };
            match i {
                prodpanel::F_TASK => {
                    let t = p.edits[i].take();
                    if !t.trim().is_empty() {
                        pr.store.add_task(&t);
                        pr.dirty_store = true;
                    }
                    Request::None
                }
                prodpanel::F_REMINDER => {
                    let (t, repeat) = vitral_productivity::store::parse_repeat(&p.edits[i].text);
                    match vitral_productivity::store::parse_when(&t, prod::now_min()) {
                        Some((text, at)) if !text.trim().is_empty() => {
                            pr.store.add_repeating(&text, at, repeat);
                            pr.dirty_store = true;
                            p.edits[i].take();
                            let at = pr.store.reminders.iter().rev().find(|r| r.text == text.trim()).map(|r| r.at).unwrap_or(at);
                            let when = vitral_core::i18n::tr(&vitral_productivity::time::describe(at, prod::now_min())).into_owned();
                            p.hint = Some(if repeat == vitral_productivity::store::Repeat::Never {
                                crate::text::trf("Combinado: aviso {}.", &when)
                            } else {
                                crate::text::trf("Combinado: aviso {} e depois {}.", &when).replacen("{}", &vitral_core::i18n::tr(repeat.label()).to_lowercase(), 1)
                            });
                            Request::Reminders
                        }
                        Some(_) => {
                            p.hint = Some("Escreva do que lembrar antes do horário.".into());
                            Request::None
                        }
                        None if t.trim().is_empty() => Request::None,
                        None => {
                            p.hint = Some("Diga quando: 15:30, amanhã 9h, 12/01 14:00 ou em 20 min.".into());
                            Request::None
                        }
                    }
                }
                _ => Request::None,
            }
        }
        PanelKind::Net | PanelKind::Sound | PanelKind::Power | PanelKind::Ai | PanelKind::Dev | PanelKind::Control => Request::None,
    }
}

/// Botões do painel de Foco.
fn panel_action(p: &mut Panel, h: PHit, pr: &mut Prod, settings: &mut Settings) -> Request {
    let now = Instant::now();
    match h {
        PHit::PomoStart => {
            if pr.pomo.is_running() {
                pr.pomo.pause(now);
            } else {
                pr.pomo.start(now);
            }
            Request::Pomodoro
        }
        PHit::PomoSkip => {
            if pr.pomo.is_active() {
                pr.pomo.skip(now);
            } else {
                pr.pomo.start(now);
            }
            Request::Pomodoro
        }
        PHit::PomoStop => {
            pr.pomo.stop();
            Request::Pomodoro
        }
        PHit::Adj(k, plus) => {
            let c = &mut pr.pomo.cfg;
            let (v, step, lo, hi) = match k {
                0 => (&mut c.focus, 5, 5, 90),
                1 => (&mut c.short, 1, 1, 30),
                2 => (&mut c.long, 5, 5, 60),
                _ => (&mut c.every, 1, 2, 8),
            };
            *v = if plus { (*v + step).min(hi) } else { v.saturating_sub(step).max(lo) };
            pr.save_pomodoro(settings);
            Request::Pomodoro
        }
        PHit::TaskAdd => submit(p, prodpanel::F_TASK, Some(pr), settings, &mut true),
        PHit::RemAdd => submit(p, prodpanel::F_REMINDER, Some(pr), settings, &mut true),
        PHit::TaskCycle(id) => {
            if let Some(t) = pr.store.tasks.iter_mut().find(|t| t.id == id) {
                t.col = (t.col + 1) % 3;
                pr.dirty_store = true;
            }
            Request::None
        }
        PHit::TaskDel(id) => {
            pr.store.tasks.retain(|t| t.id != id);
            pr.dirty_store = true;
            Request::None
        }
        PHit::NoteNew => {
            let id = pr.store.add_note("");
            p.note_open = Some(id);
            p.edits[prodpanel::F_NOTE].set("");
            p.focus_edit = Some(prodpanel::F_NOTE);
            Request::None
        }
        PHit::NoteOpen(id) => {
            let text = pr.store.notes.iter().find(|n| n.id == id).map(|n| n.text.clone()).unwrap_or_default();
            p.note_open = Some(id);
            p.edits[prodpanel::F_NOTE].set(&text);
            p.focus_edit = Some(prodpanel::F_NOTE);
            Request::None
        }
        PHit::NoteBack => {
            close_note(p, pr);
            Request::None
        }
        PHit::NoteDel => {
            if let Some(id) = p.note_open.take() {
                pr.store.notes.retain(|n| n.id != id);
                pr.dirty_store = true;
            }
            p.focus_edit = None;
            Request::None
        }
        PHit::RemDel(id) => {
            pr.store.reminders.retain(|r| r.id != id);
            pr.dirty_store = true;
            Request::Reminders
        }
        PHit::RemRepeat(id) => {
            if let Some(cur) = pr.store.reminders.iter().find(|r| r.id == id).map(|r| r.repeat) {
                pr.store.set_repeat(id, cur.cycle(), prod::now_min());
                pr.dirty_store = true;
            }
            Request::Reminders
        }
        _ => Request::None,
    }
}

/// Retângulo em DIP → pixels.
pub(crate) fn sr(c: &Ctx, r: D2D_RECT_F) -> D2D_RECT_F {
    D2D_RECT_F { left: c.s(r.left), top: c.s(r.top), right: c.s(r.right), bottom: c.s(r.bottom) }
}

fn apply_slider(h: PHit, v: f32, volume: Option<&vitral_system::volume::VolumeWatcher>, hmon: HMONITOR, bright: &mut Option<u32>, p: &mut Panel) {
    match h {
        PHit::AppVol(i) => {
            if let Some((a, _)) = p.audio.apps.get_mut(i as usize) {
                a.volume = v;
                if v > 0.0 {
                    a.muted = false;
                }
                vitral_system::audio::set_app(&a.key, Some(v), None);
            }
        }
        PHit::MicVol => {
            if let Some((cur, _)) = &mut p.audio.mic {
                // Só quando o número muda (arrastar manda muitos avisos iguais). O mudo fica como está.
                if (*cur * 100.0).round() != (v * 100.0).round() {
                    *cur = v;
                    vitral_system::mic::set_level(v);
                }
            }
        }
        PHit::Volume => {
            if let Some(vw) = volume {
                vw.set(v);
            }
        }
        PHit::Brightness => {
            let pct = (v * 100.0).round() as u32;
            *bright = Some(pct);
            let ext = p.data.lock().unwrap().ext_brightness.is_some();
            if ext {
                p.data.lock().unwrap().ext_brightness = Some(pct);
            }
            // Mudar o brilho demora um pouco: fora da interface, só o último valor vale.
            static PENDING: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(u32::MAX);
            static BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            use std::sync::atomic::Ordering::SeqCst;
            PENDING.store(pct, SeqCst);
            if !BUSY.swap(true, SeqCst) {
                let hm = hmon.0 as isize;
                std::thread::spawn(move || {
                    loop {
                        let v = PENDING.swap(u32::MAX, SeqCst);
                        if v == u32::MAX {
                            break;
                        }
                        if ext {
                            vitral_system::brightness::ddc_set(HMONITOR(hm as *mut _), v);
                        } else {
                            vitral_system::brightness::set_internal(v);
                        }
                    }
                    BUSY.store(false, SeqCst);
                });
            }
        }
        _ => {}
    }
}

// ---------- uso das IAs ----------

/// IAs fixadas/ocultas. Versões antigas guardavam cada limite ("codex.semana"): vira a IA ("codex").
fn ai_keys_setting(settings: &Settings, key: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for k in list_setting(settings, key) {
        // Antes de dez/2026 a IA se chamava "codex"; agora o saldo é do ChatGPT inteiro.
        let g = match vitral_productivity::aiusage::group_key(&k) {
            "codex" => "chatgpt".to_string(),
            g => g.to_string(),
        };
        if !out.contains(&g) {
            out.push(g);
        }
    }
    out
}

fn list_setting(settings: &Settings, key: &str) -> Vec<String> {
    settings.get(key).unwrap_or("").split(',').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect()
}

fn save_list(settings: &mut Settings, key: &str, v: &[String]) {
    settings.set(key, &v.join(","));
    let _ = settings.save();
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Verde até 60%, amarelo até 85%, vermelho depois.
fn ai_color(pct: f32) -> (f32, f32, f32) {
    if pct < 60.0 {
        (0.36, 0.82, 0.52)
    } else if pct < 85.0 {
        (1.0, 0.76, 0.3)
    } else {
        (1.0, 0.42, 0.42)
    }
}

/// "em 2 h 13 min", "em 8 min", "em 3 dias".
fn ai_in(secs: i64) -> String {
    let m = (secs.max(0) + 59) / 60;
    if m < 60 {
        format!("em {m} min")
    } else if m < 48 * 60 {
        format!("em {} h {:02} min", m / 60, m % 60)
    } else {
        format!("em {} dias", m / 1440)
    }
}

fn draw_dev(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &[vitral_system::devports::DevServer]) {
    let pad = 16.0;
    let w = pw - pad * 2.0;
    let mut y = pad;
    c.white(0.95);
    text::draw(c.d2d, &c.fonts.title, c.brush, "Servidores abertos", sr(c, rect(pad, y, w, 20.0)));
    y += 30.0;
    if v.is_empty() {
        c.white(0.55);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Nenhum servidor de desenvolvimento aberto agora.", sr(c, rect(pad, y, w, 16.0)));
        return;
    }
    for d in v {
        c.white(0.07);
        c.fill_round(sr(c, rect(pad - 6.0, y - 4.0, w + 12.0, 54.0)), c.s(10.0));
        c.color(0.36, 0.82, 0.52, 1.0);
        c.fill_round(sr(c, rect(pad, y + 8.0, 7.0, 7.0)), c.s(3.5));
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.body, c.brush, &format!("localhost:{}", d.port), sr(c, rect(pad + 14.0, y, w * 0.5, 22.0)));
        c.white(0.5);
        text::draw(c.d2d, &c.fonts.small, c.brush, &d.program, sr(c, rect(pad + 14.0, y + 22.0, w * 0.4, 16.0)));
        let bw = 58.0;
        let mut bx = pad + w - bw * 3.0 - 12.0;
        for (hit, label) in [(PHit::DevOpen(d.port), "Abrir"), (PHit::DevCopy(d.port), "Copiar"), (PHit::DevStop(d.pid), "Parar")] {
            let r = rect(bx, y + 8.0, bw, 28.0);
            link(c, r, hover == Some(hit), label);
            hits.push((hit, r));
            bx += bw + 6.0;
        }
        y += 62.0;
    }
}

/// Painel do uso das IAs: limites do mais urgente para o menos, com previsão no ritmo atual.
/// Devolve a altura do conteúdo e as chaves dos limites mostrados (para Fixar/Ocultar).
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn draw_ai(
    c: &Ctx,
    pw: f32,
    hits: &mut Vec<(PHit, D2D_RECT_F)>,
    hover: Option<PHit>,
    v: &[vitral_productivity::aiusage::Usage],
    pinned: &[String],
    hidden: &[String],
    keys: &mut Vec<String>,
    icons: &[(&'static str, windows::Win32::Graphics::Direct2D::ID2D1Bitmap1)],
) -> f32 {
    use vitral_productivity::aiusage::Status;
    let pad = 14.0;
    let w = pw - pad * 2.0;
    let now = unix_now();
    let mut y = pad;
    c.white(0.95);
    text::draw(c.d2d, &c.fonts.title, c.brush, "Uso das IAs", sr(c, rect(pad + 2.0, y, w, 20.0)));
    c.white(0.45);
    text::draw(c.d2d, &c.fonts.small, c.brush, "O que acaba antes aparece primeiro", sr(c, rect(pad + 2.0, y + 20.0, w, 16.0)));
    y += 44.0;
    if v.is_empty() {
        c.white(0.6);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Lendo…", sr(c, rect(pad + 2.0, y, w, 16.0)));
        return y + 30.0;
    }
    // Ícone do app da IA; sem o app neste PC, um selo redondo com a inicial, na cor dela.
    let badge = |x: f32, y: f32, name: &str| {
        if let Some((_, bmp)) = icons.iter().find(|i| i.0 == ai_short(name)) {
            unsafe {
                c.d2d.DrawBitmap(bmp, Some(&sr(c, rect(x, y, 30.0, 30.0))), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
            }
            return;
        }
        let (r, g, b) = ai_brand(name);
        c.color(r, g, b, 0.22);
        c.fill_round(sr(c, rect(x, y, 30.0, 30.0)), c.s(15.0));
        c.color(r, g, b, 1.0);
        let initial: String = name.chars().next().map(|ch| ch.to_uppercase().collect()).unwrap_or_default();
        text::draw(c.d2d, &c.fonts.lyric, c.brush, &initial, sr(c, rect(x, y + 5.0, 30.0, 20.0)));
    };
    keys.clear();
    for g in vitral_productivity::aiusage::groups(v, now).into_iter().filter(|g| !hidden.contains(&g.key)) {
        let i = keys.len() as u8;
        keys.push(g.key.clone());
        let n = g.metrics.len() as f32;
        // ChatGPT e Gemini: mais uma linha para o chat/app, que a OpenAI e o Google só mostram no
        // próprio app (não entregam o número a outros programas).
        let extra = match g.key.as_str() {
            "chatgpt" => Some(("Chat", "A OpenAI só mostra no ChatGPT", "Ver no ChatGPT", 2u8)),
            "antigravity" => Some(("Chat do Gemini", "O Google só mostra no Gemini", "Ver no Gemini", 3u8)),
            _ => None,
        };
        let card_h = 46.0 + n * 66.0 + if extra.is_some() { 50.0 } else { 0.0 };
        c.white(0.06);
        c.fill_round(sr(c, rect(pad, y, w, card_h)), c.s(12.0));
        let x = pad + 10.0;
        let iw = w - 20.0;
        // Cabeçalho: ícone, nome, plano e os botões de fixar e ocultar.
        badge(x, y + 10.0, g.short);
        c.white(0.95);
        text::draw(c.d2d, &c.fonts.title, c.brush, g.short, sr(c, rect(x + 40.0, y + 9.0, iw - 110.0, 18.0)));
        let plan = v.iter().find(|u| u.provider == g.provider).and_then(|u| u.plan.clone());
        let sub = match (plan, g.key.as_str()) {
            (Some(p), _) => Some(crate::text::trf("Plano {}", &p)),
            _ => None,
        };
        if let Some(sub) = sub {
            c.white(0.5);
            text::draw(c.d2d, &c.fonts.small, c.brush, &sub, sr(c, rect(x + 40.0, y + 26.0, iw - 110.0, 16.0)));
        }
        let is_pinned = pinned.contains(&g.key);
        for (k, (id, glyph)) in [(PHit::AiPin(i), if is_pinned { "\u{E841}" } else { "\u{E718}" }), (PHit::AiHide(i), "\u{E711}")].into_iter().enumerate() {
            let r = rect(x + iw - 56.0 + k as f32 * 30.0, y + 12.0, 26.0, 24.0);
            {
                let a = crate::hoverfx::mix(&r, hover == Some(id), 0.0, 0.14);
                if a > 0.002 {
                    c.white(a);
                    c.fill_round(sr(c, r), c.s(7.0));
                }
            }
            if k == 0 && is_pinned {
                c.accent(1.0);
            } else {
                c.white(if hover == Some(id) { 0.95 } else { 0.6 });
            }
            text::draw(c.d2d, &c.fonts.icon, c.brush, glyph, sr(c, r));
            hits.push((id, r));
        }
        // Os limites da IA, um embaixo do outro, no mesmo cartão.
        let mut sy = y + 46.0;
        for (j, m) in g.metrics.iter().enumerate() {
            if j > 0 {
                c.white(0.07);
                c.fill_round(sr(c, rect(x, sy - 6.0, iw, 1.0)), 0.0);
            }
            let used = m.used(now);
            let col = ai_color(used);
            c.white(0.75);
            text::draw(c.d2d, &c.fonts.small, c.brush, &vitral_core::i18n::tr(m.label), sr(c, rect(x, sy, iw - 70.0, 16.0)));
            c.color(col.0, col.1, col.2, 1.0);
            text::draw(c.d2d, &c.fonts.title_right, c.brush, &format!("{used:.0}%"), sr(c, rect(x + iw - 80.0, sy - 2.0, 80.0, 20.0)));
            let by = sy + 20.0;
            c.white(0.12);
            c.fill_round(sr(c, rect(x, by, iw, 8.0)), c.s(4.0));
            c.color(col.0, col.1, col.2, 0.95);
            if used > 0.5 {
                c.fill_round(sr(c, rect(x, by, (iw * used.min(100.0) / 100.0).max(8.0), 8.0)), c.s(4.0));
            }
            let when = if now >= m.win.resets_at {
                vitral_core::i18n::tr("Já renovou").into_owned()
            } else {
                let local = prod::utc_to_local(m.win.resets_at.div_euclid(60));
                format!("{} · {}", crate::text::trf("Renova {}", &vitral_core::i18n::tr(&vitral_productivity::time::describe(local, prod::now_min()))), vitral_core::i18n::tr(&ai_in(m.win.resets_at - now)))
            };
            c.white(0.6);
            text::draw(c.d2d, &c.fonts.small, c.brush, &when, sr(c, rect(x, by + 12.0, iw, 16.0)));
            // Previsão no ritmo atual.
            let (txt, warn) = match m.pace(now) {
                Some(p) => match p.runs_out_at {
                    Some(t) if t <= now => ("Acabou: espere renovar".to_string(), true),
                    Some(t) => (crate::text::trf("No ritmo atual acaba em {}", &vitral_core::i18n::tr(&ai_in(t - now))), true),
                    None => (format!("No ritmo atual: ~{:.0}% ao renovar", p.at_reset.min(100.0)), false),
                },
                None if now >= m.win.resets_at => ("Sem uso registrado desde que renovou".to_string(), false),
                None => ("Pouco uso ainda para prever".to_string(), false),
            };
            if warn {
                c.color(1.0, 0.62, 0.36, 1.0);
            } else {
                c.white(0.45);
            }
            text::draw(c.d2d, &c.fonts.small_icon, c.brush, if warn { "\u{E7BA}" } else { "\u{E916}" }, sr(c, rect(x, by + 29.0, 12.0, 16.0)));
            text::draw(c.d2d, &c.fonts.small, c.brush, &vitral_core::i18n::tr(&txt), sr(c, rect(x + 16.0, by + 28.0, iw - 16.0, 16.0)));
            sy += 66.0;
        }
        if let Some((label, note, button, which)) = extra {
            c.white(0.07);
            c.fill_round(sr(c, rect(x, sy - 6.0, iw, 1.0)), 0.0);
            c.white(0.75);
            text::draw(c.d2d, &c.fonts.small, c.brush, &vitral_core::i18n::tr(label), sr(c, rect(x, sy, iw - 130.0, 16.0)));
            c.white(0.5);
            text::draw(c.d2d, &c.fonts.small, c.brush, &vitral_core::i18n::tr(note), sr(c, rect(x, sy + 18.0, iw - 130.0, 16.0)));
            let r = rect(x + iw - 122.0, sy + 2.0, 122.0, 28.0);
            let id = PHit::AiConnect(which);
            link(c, r, hover == Some(id), button);
            hits.push((id, r));
        }
        y += card_h + 8.0;
    }
    for u in v.iter().filter(|u| u.status != Status::Ok) {
        // Claude sem números: botão para conectar.
        let is_gemini = u.provider == vitral_productivity::aiusage::GEMINI;
        let connect = (u.provider == "Claude" && matches!(u.status, Status::Expired | Status::NoData | Status::NeedsPermission))
            || (is_gemini && matches!(u.status, Status::Expired | Status::NeedsPermission | Status::Unsupported));
        let card_h = if connect { 88.0 } else { 52.0 };
        c.white(0.05);
        c.fill_round(sr(c, rect(pad, y, w, card_h)), c.s(12.0));
        badge(pad + 10.0, y + 11.0, u.provider);
        c.white(0.85);
        text::draw(c.d2d, &c.fonts.body, c.brush, u.provider, sr(c, rect(pad + 50.0, y + 8.0, w - 60.0, 18.0)));
        let msg = match u.status {
            Status::NotInstalled => "Não encontrado neste PC.",
            Status::NoData if connect => "Sem login do Claude Code neste PC.",
            Status::NoData => "Use uma vez para aparecerem os números.",
            Status::NeedsPermission if is_gemini => "Consulta o uso na internet pelo Antigravity CLI.",
            Status::NeedsPermission => "Consulta o uso na internet com o login do Claude Code.",
            Status::Expired if is_gemini => "Entre no Antigravity CLI uma vez.",
            Status::Expired => "Login do Claude Code vencido.",
            Status::Offline => "Sem resposta do servidor agora; tento de novo em 3 min.",
            _ => "Instale o Antigravity CLI para ver os números.",
        };
        c.white(0.5);
        text::draw(c.d2d, &c.fonts.small, c.brush, msg, sr(c, rect(pad + 50.0, y + 27.0, w - 60.0, 16.0)));
        if connect {
            let r = rect(pad + 50.0, y + 50.0, 150.0, 28.0);
            let label = match u.status {
                Status::NeedsPermission => "Ligar a consulta",
                Status::Unsupported => "Como instalar",
                _ if is_gemini => "Entrar no Antigravity",
                _ => "Conectar o Claude",
            };
            let id = PHit::AiConnect(is_gemini as u8);
            link(c, r, hover == Some(id), label);
            hits.push((id, r));
        }
        y += card_h + 8.0;
    }
    if !hidden.is_empty() {
        let r = rect(pad, y, w, 28.0);
        link(c, r, hover == Some(PHit::AiUnhide), &format!("Mostrar {} limite(s) oculto(s)", hidden.len()));
        hits.push((PHit::AiUnhide, r));
        y += 36.0;
    }
    y + 2.0
}

/// Uma ficha de IA na barra (já medida).
struct AiChipView {
    short: &'static str,
    icon: Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap1>,
    /// Largura do ícone (ou do nome) antes dos números.
    lead: f32,
    /// (marca, número, uso %, largura da marca, largura do número).
    parts: Vec<(String, String, f32, f32, f32)>,
    w: f32,
}

/// Nome curto da IA (o mesmo dos limites): "Codex", "Claude" ou "Gemini".
fn ai_short(name: &str) -> &'static str {
    let n = name.to_lowercase();
    if n.contains("claude") {
        "Claude"
    } else if n.contains("codex") || n.contains("chatgpt") || n.contains("openai") {
        "ChatGPT"
    } else if n.contains("gemini") {
        "Gemini"
    } else if n.contains("antigravity") {
        "Antigravity"
    } else {
        "IA"
    }
}

/// Acha o app de cada IA neste PC (menu Iniciar e atalhos fixados), para usar o ícone dele.
/// Chamar fora da interface (lê o menu Iniciar).
fn find_ai_apps() -> Vec<(&'static str, String)> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let mut apps: Vec<(String, String)> = crate::apps::all_apps().into_iter().map(|(n, id)| (n.to_lowercase(), format!("shell:AppsFolder\\{id}"))).collect();
    for p in crate::apps::taskbar_pins() {
        let stem = std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        apps.push((stem, p));
    }
    // Em ordem de preferência: o app oficial primeiro.
    let wants: [(&'static str, &[&str]); 4] = [("Claude", &["claude"]), ("ChatGPT", &["chatgpt", "codex", "openai"]), ("Gemini", &["gemini", "antigravity"]), ("Antigravity", &["antigravity"])];
    let mut out = Vec::new();
    for (short, names) in wants {
        let hit = names.iter().find_map(|n| apps.iter().find(|(a, _)| a == n).or_else(|| apps.iter().find(|(a, _)| a.starts_with(n))));
        if let Some((_, launch)) = hit {
            out.push((short, launch.clone()));
        }
    }
    out
}

/// Cor de cada IA (para o selo).
fn ai_brand(name: &str) -> (f32, f32, f32) {
    let n = name.to_lowercase();
    if n.contains("claude") {
        (0.93, 0.55, 0.40)
    } else if n.contains("codex") || n.contains("openai") || n.contains("chatgpt") {
        (0.45, 0.85, 0.70)
    } else if n.contains("gemini") || n.contains("antigravity") {
        (0.45, 0.62, 1.0)
    } else {
        (0.75, 0.75, 0.8)
    }
}

/// Valor (0 a 1) do ponto `pt` numa barra: de baixo para cima se ela for em pé.
/// Teclado nos painéis: setas e Tab mudam o item escolhido (o mais perto naquela direção),
/// Enter e Espaço devolvem o meio dele para ser apertado. None = tecla não é de navegação;
/// Some(None) = só andou o foco; Some(Some(ponto)) = apertar ali.
fn key_nav(p: &mut Panel, vk: u16) -> Option<Option<(f32, f32)>> {
    let center = |r: &D2D_RECT_F| ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5);
    let cur = p.kfocus.and_then(|f| p.hits.iter().position(|(h, _)| *h == f));
    let dir: (f32, f32) = match vk {
        0x25 => (-1.0, 0.0),
        0x27 => (1.0, 0.0),
        0x26 => (0.0, -1.0),
        0x28 => (0.0, 1.0),
        0x09 => {
            // Tab: próximo na ordem (Shift+Tab: anterior).
            let back = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(0x10) } < 0;
            let n = p.hits.len();
            if n > 0 {
                let i = match cur {
                    Some(i) if back => (i + n - 1) % n,
                    Some(i) => (i + 1) % n,
                    None => 0,
                };
                p.kfocus = Some(p.hits[i].0);
            }
            return Some(None);
        }
        0x0D | 0x20 => {
            let r = cur.map(|i| p.hits[i].1)?;
            // As barras não são "apertadas": ficam com +/-.
            if matches!(p.kfocus, Some(PHit::Volume | PHit::Brightness | PHit::AppVol(_) | PHit::MicVol)) {
                return Some(None);
            }
            return Some(Some(center(&r)));
        }
        _ => return None,
    };
    let Some(i) = cur else {
        p.kfocus = p.hits.first().map(|(h, _)| *h);
        return Some(None);
    };
    let (cx, cy) = center(&p.hits[i].1);
    let best = p
        .hits
        .iter()
        .enumerate()
        .filter(|(k, _)| *k != i)
        .filter_map(|(_, (h, r))| {
            let (x, y) = center(r);
            let (dx, dy) = (x - cx, y - cy);
            let along = dx * dir.0 + dy * dir.1;
            if along <= 2.0 {
                return None;
            }
            let side = (dx * dir.1).abs() + (dy * dir.0).abs();
            Some((along + side * 2.0, *h))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, h)) = best {
        p.kfocus = Some(h);
    }
    Some(None)
}

fn slider_value(r: &D2D_RECT_F, pt: (f32, f32)) -> f32 {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if h > w * 1.4 {
        // Margem embaixo e em cima para dar para chegar a 0% e 100% com folga.
        ((r.bottom - 8.0 - pt.1) / (h - 16.0)).clamp(0.0, 1.0)
    } else {
        ((pt.0 - r.left) / w).clamp(0.0, 1.0)
    }
}

fn slider(c: &Ctx, r: D2D_RECT_F, v: f32) {
    let cy = (r.top + r.bottom) * 0.5;
    c.white(0.18);
    c.fill_round(sr(c, rect(r.left, cy - 3.0, r.right - r.left, 6.0)), c.s(3.0));
    c.white(0.92);
    let fw = (r.right - r.left) * v.clamp(0.0, 1.0);
    c.fill_round(sr(c, rect(r.left, cy - 3.0, fw.max(6.0), 6.0)), c.s(3.0));
    c.fill_round(sr(c, rect(r.left + fw - 8.0, cy - 8.0, 16.0, 16.0)), c.s(8.0));
}

pub(crate) fn link(c: &Ctx, r: D2D_RECT_F, hover: bool, label: &str) {
    c.white(crate::hoverfx::mix(&r, hover, 0.1, 0.2));
    c.fill_round(sr(c, r), c.s(8.0));
    c.white(0.9);
    text::draw(c.d2d, &c.fonts.button, c.brush, label, sr(c, r));
}

/// Saídas de som (clique para trocar), volume por programa e atalhos do Windows.
fn draw_audio(c: &Ctx, pw: f32, pad: f32, mut y: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, a: &AudioView) -> f32 {
    let w = pw - pad * 2.0;
    if !a.outputs.is_empty() {
        c.white(0.6);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Saída", sr(c, rect(pad, y, 100.0, 14.0)));
        y += 18.0;
        for (i, o) in a.outputs.iter().enumerate() {
            let r = rect(pad - 4.0, y, w + 8.0, 26.0);
            let id = PHit::Output(i as u8);
            if o.default {
                c.white(0.14);
                c.fill_round(sr(c, r), c.s(8.0));
            } else if hover == Some(id) {
                c.white(0.08);
                c.fill_round(sr(c, r), c.s(8.0));
            }
            let g = if o.full.to_lowercase().contains("fone") || o.full.to_lowercase().contains("headphone") || o.full.to_lowercase().contains("headset") {
                glyph::HEADPHONE
            } else {
                glyph::VOLUME
            };
            c.white(if o.default { 0.95 } else { 0.6 });
            text::draw(c.d2d, &c.fonts.icon, c.brush, g, sr(c, rect(pad, y, 24.0, 26.0)));
            text::draw(c.d2d, &c.fonts.body, c.brush, &o.full, sr(c, rect(pad + 30.0, y + 2.0, w - 56.0, 22.0)));
            if o.default {
                c.color(0.35, 0.85, 0.45, 1.0);
                text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::CHECK, sr(c, rect(pad + w - 24.0, y, 24.0, 26.0)));
            }
            hits.push((id, r));
            y += 28.0;
        }
        y += 6.0;
    }
    if !a.inputs.is_empty() {
        c.white(0.6);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Entrada", sr(c, rect(pad, y, 100.0, 14.0)));
        y += 18.0;
        for (i, o) in a.inputs.iter().enumerate() {
            let r = rect(pad - 4.0, y, w + 8.0, 26.0);
            let id = PHit::Input(i as u8);
            if o.default {
                c.white(0.14);
                c.fill_round(sr(c, r), c.s(8.0));
            } else if hover == Some(id) {
                c.white(0.08);
                c.fill_round(sr(c, r), c.s(8.0));
            }
            c.white(if o.default { 0.95 } else { 0.6 });
            text::draw(c.d2d, &c.fonts.icon, c.brush, "\u{E720}", sr(c, rect(pad, y, 24.0, 26.0)));
            text::draw(c.d2d, &c.fonts.body, c.brush, &o.full, sr(c, rect(pad + 30.0, y + 2.0, w - 56.0, 22.0)));
            if o.default {
                c.color(0.35, 0.85, 0.45, 1.0);
                text::draw(c.d2d, &c.fonts.icon, c.brush, glyph::CHECK, sr(c, rect(pad + w - 24.0, y, 24.0, 26.0)));
            }
            hits.push((id, r));
            y += 28.0;
        }
        y += 6.0;
    }
    if !a.apps.is_empty() {
        c.white(0.6);
        text::draw(c.d2d, &c.fonts.small, c.brush, "Volume por app", sr(c, rect(pad, y, 160.0, 14.0)));
        y += 18.0;
        let nw = 104.0;
        for (i, (app, name)) in a.apps.iter().enumerate() {
            let mr = rect(pad - 4.0, y, nw, 26.0);
            let mid = PHit::AppMute(i as u8);
            {
                let a = crate::hoverfx::mix(&mr, hover == Some(mid), 0.0, 0.1);
                if a > 0.002 {
                    c.white(a);
                    c.fill_round(sr(c, mr), c.s(8.0));
                }
            }
            c.white(if app.muted { 0.4 } else { 0.9 });
            text::draw(c.d2d, &c.fonts.icon, c.brush, if app.muted { glyph::MUTE } else { glyph::VOLUME }, sr(c, rect(pad, y, 18.0, 26.0)));
            text::draw(c.d2d, &c.fonts.small, c.brush, name, sr(c, rect(pad + 22.0, y + 5.0, nw - 28.0, 16.0)));
            hits.push((mid, mr));
            let r = rect(pad + nw + 6.0, y, w - nw - 6.0 - 40.0, 26.0);
            slider(c, r, if app.muted { 0.0 } else { app.volume });
            hits.push((PHit::AppVol(i as u8), r));
            c.white(0.7);
            text::draw(c.d2d, &c.fonts.body_right, c.brush, &format!("{:.0}%", app.volume * 100.0), sr(c, rect(pw - pad - 40.0, y, 40.0, 26.0)));
            y += 30.0;
        }
        y += 4.0;
    }
    // Perfis: clique aplica (vazio: guarda o som de agora); botão direito guarda por cima.
    c.white(0.6);
    text::draw(c.d2d, &c.fonts.small, c.brush, "Perfis · botão direito guarda o som de agora", sr(c, rect(pad, y, w, 14.0)));
    y += 18.0;
    let pw3 = (w - 16.0) / 3.0;
    for (k, slot) in a.profiles.iter().enumerate() {
        let r = rect(pad + k as f32 * (pw3 + 8.0), y, pw3, 30.0);
        let id = PHit::Profile(k as u8);
        let label = match slot {
            Some(s) if !s.label.is_empty() => format!("{} · {}", k + 1, s.label),
            Some(_) => format!("{} {}", vitral_core::i18n::tr("Perfil"), k + 1),
            None => format!("+ {} {}", vitral_core::i18n::tr("Guardar"), k + 1),
        };
        link(c, r, hover == Some(id), &label);
        hits.push((id, r));
    }
    y += 38.0;
    let lw = (w - 16.0) / 3.0;
    for (k, (id, label)) in [(PHit::Mixer, "Mixer do Windows"), (PHit::SoundSettings, "Configurações de som"), (PHit::AudioRestore, "Restaurar")].into_iter().enumerate() {
        let r = rect(pad + k as f32 * (lw + 8.0), y, lw, 30.0);
        link(c, r, hover == Some(id) || (id == PHit::AudioRestore && a.before.is_some() && hover == Some(id)), label);
        hits.push((id, r));
    }
    y + 40.0
}

/// Painel da rede: só o que é conexão. Devolve a altura do conteúdo.
fn draw_net(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, radios: Option<Radios>, net: &NetState, bt_denied: bool) -> f32 {
    let pad = 14.0;
    let tw = (pw - pad * 3.0) * 0.5;
    let th = 74.0;
    let wifi_on = radios.and_then(|r| r.wifi);
    let wifi_sub = match (wifi_on, net.kind) {
        (Some(false), _) => "Desligado".to_string(),
        (_, NetKind::Wifi) => net.name.clone(),
        (_, NetKind::Ethernet) => "Cabo conectado".to_string(),
        (None, _) if radios.is_none() => "…".to_string(),
        (None, _) => "Sem Wi-Fi".to_string(),
        _ => "Sem conexão".to_string(),
    };
    let bt = radios.and_then(|r| r.bluetooth);
    let bt_sub = match bt {
        _ if bt_denied => "Bloqueado pelo Windows",
        Some(true) => "Ligado",
        Some(false) => "Desligado",
        None if radios.is_none() => "…",
        None => "Indisponível",
    };
    // Os de cima ligam e desligam; os outros abrem o que o Windows oferece para eles.
    let tiles: [(PHit, Option<bool>, &str, &str, String); 6] = [
        (PHit::Wifi, wifi_on, glyph::WIFI, "Wi-Fi", wifi_sub),
        (PHit::Bluetooth, bt, glyph::BLUETOOTH, "Bluetooth", bt_sub.to_string()),
        (PHit::Cast, Some(false), "\u{EC15}", "Projetar", "TV ou monitor sem fio".to_string()),
        (PHit::Airplane, Some(false), "\u{E709}", "Modo avião", "Configurar".to_string()),
        (PHit::Hotspot, Some(false), "\u{E88A}", "Ponto de acesso", "Compartilhar a internet".to_string()),
        (PHit::Vpn, Some(false), "\u{E705}", "VPN", "Conectar".to_string()),
    ];
    let _ = (tw, th);
    let mut y = pad;
    // Em cima: Wi-Fi e Bluetooth em blocos largos (acesos = claros, com o ícone colorido).
    let ww = (pw - pad * 2.0 - 10.0) * 0.5;
    for (k, (id, on, g, title, sub)) in tiles.iter().take(2).enumerate() {
        let r = rect(pad + k as f32 * (ww + 10.0), y, ww, 62.0);
        wide_tile(c, r, *on, hover == Some(*id), g, title, sub);
        hits.push((*id, r));
    }
    y += 62.0 + 14.0;
    // Embaixo: botões redondos com o nome embaixo.
    let cw = (pw - pad * 2.0) / 4.0;
    for (k, (id, _, g, title, _)) in tiles.iter().skip(2).enumerate() {
        let d = 52.0;
        let r = rect(pad + k as f32 * cw + (cw - d) * 0.5, y, d, d);
        round_toggle(c, r, None, hover == Some(*id), g);
        c.white(0.8);
        text::draw(c.d2d, &c.fonts.small_center, c.brush, title, sr(c, rect(pad + k as f32 * cw, y + d + 5.0, cw, 15.0)));
        hits.push((*id, r));
    }
    y += 52.0 + 5.0 + 15.0 + 14.0;
    let lw = (pw - pad * 2.0 - 16.0) / 3.0;
    for (k, (id, label)) in [(PHit::Networks, "Redes Wi-Fi"), (PHit::Devices, "Dispositivos"), (PHit::Settings, "Configurações")].into_iter().enumerate() {
        let r = rect(pad + k as f32 * (lw + 8.0), y, lw, 30.0);
        pill_link(c, r, hover == Some(id), label);
        hits.push((id, r));
    }
    y + 30.0 + pad
}

/// Microfone: mudo à esquerda, a barra do volume e o número.
fn draw_mic(c: &Ctx, r: D2D_RECT_F, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, (v, muted): (f32, bool)) {
    let h = r.bottom - r.top;
    c.white(0.09);
    c.fill_round(sr(c, r), c.s(h * 0.5));
    let b = rect(r.left + 5.0, r.top + 5.0, h - 10.0, h - 10.0);
    // Aceso = mudo, como o botão de mudo do som.
    round_toggle(c, b, Some(muted), hover == Some(PHit::MicMute), if muted { glyph::MIC_OFF } else { glyph::MIC });
    hits.push((PHit::MicMute, b));
    let s = rect(b.right + 16.0, r.top + 4.0, r.right - b.right - 16.0 - 58.0, h - 8.0);
    slider(c, s, v);
    hits.push((PHit::MicVol, s));
    c.white(if muted { 0.5 } else { 0.85 });
    text::draw(c.d2d, &c.fonts.body_right, c.brush, &format!("{:.0}%", v * 100.0), sr(c, rect(r.right - 56.0, r.top, 42.0, h)));
}

/// O que as duas listas têm em comum.
struct ListView<'a> {
    busy: Option<&'a str>,
    note: Option<&'static str>,
    first: usize,
}

/// Título com a seta de voltar e o botão de procurar de novo. Devolve onde a lista começa.
fn list_head(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, title: &str) -> f32 {
    let pad = 14.0;
    for (id, g, x) in [(PHit::ListBack, glyph::LEFT, pad - 4.0), (PHit::ListRefresh, "\u{E72C}", pw - pad - 28.0)] {
        let r = rect(x, pad - 2.0, 32.0, 32.0);
        let a = crate::hoverfx::mix(&r, hover == Some(id), 0.0, 0.15);
        if a > 0.002 {
            c.white(a);
            c.fill_round(sr(c, r), c.s(16.0));
        }
        c.white(0.9);
        text::draw(c.d2d, &c.fonts.icon, c.brush, g, sr(c, r));
        hits.push((id, r));
    }
    c.white(0.95);
    text::draw(c.d2d, &c.fonts.title, c.brush, title, sr(c, rect(pad + 36.0, pad + 4.0, pw - pad * 2.0 - 76.0, 20.0)));
    pad + 42.0
}

/// Frase no lugar da lista (vazia, procurando, sem permissão). Devolve onde ela termina.
fn list_note(c: &Ctx, pw: f32, y: f32, t: &str) -> f32 {
    let full = vitral_core::i18n::tr(t);
    // Quebra em linhas curtas: a caixa de texto do painel é de uma linha só.
    let per = ((pw - 36.0) / 6.4) as usize;
    let mut lines: Vec<String> = vec![String::new()];
    let wide = |s: &str| s.chars().map(|c| if c as u32 > 0x2E80 { 2 } else { 1 }).sum::<usize>();
    // Japonês e chinês não separam palavras com espaço: quebra em qualquer letra.
    let parts: Vec<String> = if full.contains(' ') { full.split(' ').map(|w| format!("{w} ")).collect() } else { full.chars().map(String::from).collect() };
    for w in parts {
        if wide(lines.last().unwrap()) + wide(w.trim_end()) > per {
            lines.push(String::new());
        }
        lines.last_mut().unwrap().push_str(&w);
    }
    c.white(0.65);
    for (i, l) in lines.iter().enumerate() {
        text::draw(c.d2d, &c.fonts.small, c.brush, l.trim_end(), sr(c, rect(18.0, y + 4.0 + i as f32 * 17.0, pw - 32.0, 16.0)));
    }
    y + 14.0 + lines.len() as f32 * 17.0
}

/// Fundo de uma linha da lista.
fn list_row(c: &Ctx, r: D2D_RECT_F, on: bool, hover: bool) {
    let a = crate::hoverfx::mix(&r, hover, if on { 0.13 } else { 0.05 }, if on { 0.17 } else { 0.11 });
    c.white(a);
    c.fill_round(sr(c, r), c.s(14.0));
}

/// Redes Wi-Fi por perto: escolher uma abre o botão de conectar (e a senha, se for nova).
#[allow(clippy::too_many_arguments)]
fn draw_networks(
    c: &Ctx,
    dw: &windows::Win32::Graphics::DirectWrite::IDWriteFactory,
    pw: f32,
    hits: &mut Vec<(PHit, D2D_RECT_F)>,
    hover: Option<PHit>,
    list: Option<&vitral_system::wlan::Listing>,
    v: &ListView,
    pick: Option<&[u8]>,
    edit: &mut TextEdit,
    focused: bool,
) -> f32 {
    use vitral_system::wlan::{Listing, Security};
    let pad = 14.0;
    let w = pw - pad * 2.0;
    let mut y = list_head(c, pw, hits, hover, "Redes Wi-Fi");
    let mut foot = vec![(PHit::WinNetworks, "Abrir no Windows")];
    match list {
        None => y = list_note(c, pw, y, "Procurando redes…"),
        Some(Listing::NoAdapter) => y = list_note(c, pw, y, "Este PC não tem Wi-Fi, ou ele está desligado."),
        Some(Listing::NeedsLocation) => {
            y = list_note(c, pw, y, "O Windows só mostra as redes por perto aos programas com a Localização ligada. Ligue-a para escolher a rede por aqui, ou abra a lista do Windows.");
            foot.insert(0, (PHit::Location, "Ligar a Localização"));
        }
        Some(Listing::Networks(n)) if n.is_empty() => y = list_note(c, pw, y, "Nenhuma rede por perto. O Wi-Fi está ligado?"),
        Some(Listing::Networks(nets)) => {
            let first = v.first.min(nets.len().saturating_sub(LIST_ROWS));
            for (i, n) in nets.iter().enumerate().skip(first).take(LIST_ROWS) {
                let open = pick == Some(n.raw.as_slice());
                let known = n.profile.is_some();
                let ask = open && !n.connected && !known && n.takes_password();
                let r = rect(pad, y, w, 44.0);
                let id = PHit::NetRow(i as u8);
                list_row(c, rect(pad, y, w, if ask { 124.0 } else if open { 84.0 } else { 44.0 }), n.connected || open, hover == Some(id));
                let g = match n.signal { 0..=25 => "\u{E872}", 26..=50 => "\u{E873}", 51..=75 => "\u{E874}", _ => glyph::WIFI };
                if n.connected { c.accent(1.0) } else { c.white(0.9) }
                text::draw(c.d2d, &c.fonts.icon, c.brush, g, sr(c, rect(pad + 8.0, y, 28.0, 44.0)));
                c.white(0.95);
                text::draw(c.d2d, &c.fonts.body, c.brush, &n.ssid, sr(c, rect(pad + 44.0, y + 4.0, w - 80.0, 20.0)));
                let busy = v.busy == Some(n.ssid.as_str());
                let sub = match n.security {
                    _ if busy => "Conectando…",
                    _ if n.connected => "Conectada",
                    _ if known => "Salva",
                    Security::Open | Security::Owe => "Aberta, sem senha",
                    Security::Other => "Protegida (conecte pelo Windows)",
                    _ => "Protegida",
                };
                c.white(0.55);
                text::draw(c.d2d, &c.fonts.small, c.brush, sub, sr(c, rect(pad + 44.0, y + 23.0, w - 80.0, 16.0)));
                if !matches!(n.security, Security::Open | Security::Owe) {
                    c.white(0.5);
                    text::draw(c.d2d, &c.fonts.small_icon, c.brush, "\u{E72E}", sr(c, rect(pad + w - 28.0, y, 16.0, 44.0)));
                }
                hits.push((id, r));
                y += 44.0;
                if ask {
                    let e = rect(pad + 10.0, y, w - 20.0, 32.0);
                    edit.draw(c, dw, &c.fonts.body, e, focused, hover == Some(PHit::Field(0)));
                    hits.push((PHit::Field(0), e));
                    y += 40.0;
                }
                if open {
                    let b = rect(pad + 10.0, y, w - 20.0, 30.0);
                    let label = if busy { "Conectando…" } else if n.connected { "Desconectar" } else if !known && n.security == Security::Other { "Abrir no Windows" } else { "Conectar" };
                    pill_link(c, b, hover == Some(PHit::NetGo) && !busy, label);
                    if !busy {
                        hits.push((PHit::NetGo, b));
                    }
                    y += 40.0;
                }
                y += 6.0;
            }
            y = list_more(c, pw, y, first, nets.len());
        }
    }
    if let Some(t) = v.note {
        y = list_note(c, pw, y, t);
    }
    list_foot(c, pw, y, hits, hover, &foot)
}

/// "+3" quando a lista tem mais linhas do que cabem.
fn list_more(c: &Ctx, pw: f32, y: f32, first: usize, n: usize) -> f32 {
    if n <= LIST_ROWS {
        return y;
    }
    c.white(0.5);
    text::draw(c.d2d, &c.fonts.small_center, c.brush, &format!("{}–{} / {n}", first + 1, (first + LIST_ROWS).min(n)), sr(c, rect(14.0, y, pw - 28.0, 16.0)));
    y + 20.0
}

fn list_foot(c: &Ctx, pw: f32, y: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, links: &[(PHit, &str)]) -> f32 {
    let pad = 14.0;
    let n = links.len() as f32;
    let lw = (pw - pad * 2.0 - 8.0 * (n - 1.0)) / n;
    for (k, (id, label)) in links.iter().enumerate() {
        let r = rect(pad + k as f32 * (lw + 8.0), y + 4.0, lw, 32.0);
        pill_link(c, r, hover == Some(*id), label);
        hits.push((*id, r));
    }
    y + 36.0 + pad
}

/// Aparelhos Bluetooth pareados; os de som têm o botão de conectar.
fn draw_devices(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, list: Option<&[vitral_system::btdevices::BtDevice]>, v: &ListView) -> f32 {
    let pad = 14.0;
    let w = pw - pad * 2.0;
    let mut y = list_head(c, pw, hits, hover, "Aparelhos Bluetooth");
    match list {
        None => y = list_note(c, pw, y, "Procurando aparelhos…"),
        Some([]) => y = list_note(c, pw, y, "Nenhum aparelho pareado com este PC."),
        Some(all) => {
            let first = v.first.min(all.len().saturating_sub(LIST_ROWS));
            for (i, d) in all.iter().enumerate().skip(first).take(LIST_ROWS) {
                let id = PHit::DeviceGo(i as u8);
                list_row(c, rect(pad, y, w, 44.0), d.connected, false);
                if d.connected { c.accent(1.0) } else { c.white(0.75) }
                text::draw(c.d2d, &c.fonts.icon, c.brush, if d.audio { glyph::HEADPHONE } else { glyph::BLUETOOTH }, sr(c, rect(pad + 8.0, y, 28.0, 44.0)));
                let bw = if d.audio { 104.0 } else { 0.0 };
                c.white(0.95);
                text::draw(c.d2d, &c.fonts.body, c.brush, &d.name, sr(c, rect(pad + 44.0, y + 4.0, w - 56.0 - bw, 20.0)));
                let busy = v.busy == Some(d.name.as_str());
                let state = vitral_core::i18n::tr(if busy { "Aguarde…" } else if d.connected { "Conectado" } else { "Pareado" });
                let sub = d.battery.map_or_else(|| state.to_string(), |b| format!("{state} · {b}%"));
                c.white(0.55);
                text::draw(c.d2d, &c.fonts.small, c.brush, &sub, sr(c, rect(pad + 44.0, y + 23.0, w - 56.0 - bw, 16.0)));
                if d.audio && !busy {
                    let b = rect(pad + w - bw - 2.0, y + 8.0, bw - 6.0, 28.0);
                    pill_link(c, b, hover == Some(id), if d.connected { "Desconectar" } else { "Conectar" });
                    hits.push((id, b));
                }
                y += 50.0;
            }
            y = list_more(c, pw, y, first, all.len());
        }
    }
    if let Some(t) = v.note {
        y = list_note(c, pw, y, t);
    }
    list_foot(c, pw, y, hits, hover, &[(PHit::BtSettings, "Parear aparelho novo")])
}

impl Panel {
    fn in_list(&self) -> bool {
        self.tab > 0 && matches!(self.kind, PanelKind::Net | PanelKind::Control)
    }

    fn enter_list(&mut self, tab: u8) {
        self.tab = tab;
        self.scroll = 0.0;
        self.pick = None;
        self.focus_edit = None;
        self.kfocus = None;
        self.data.lock().unwrap().note = None;
    }

    fn leave_list(&mut self) {
        self.enter_list(0);
        self.edits[0].take();
    }

    fn network(&self, i: usize) -> Option<vitral_system::wlan::Network> {
        match &self.data.lock().unwrap().wifi {
            Some(vitral_system::wlan::Listing::Networks(v)) => v.get(i).cloned(),
            _ => None,
        }
    }

    fn list_len(&self) -> usize {
        let d = self.data.lock().unwrap();
        match (self.tab, &d.wifi) {
            (TAB_NETWORKS, Some(vitral_system::wlan::Listing::Networks(v))) => v.len(),
            (TAB_DEVICES, _) => d.devices.as_ref().map_or(0, |v| v.len()),
            _ => 0,
        }
    }
}

/// Roda `f` fora da interface e avisa o painel no fim. O painel fechou: o resultado se perde.
fn in_background(p: &Panel, notify: HWND, f: impl FnOnce(&Mutex<PanelData>, &dyn Fn()) + Send + 'static) {
    let data = p.data.clone();
    let notify = notify.0 as isize;
    let _ = std::thread::Builder::new().name("redes".into()).stack_size(256 * 1024).spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let post = || unsafe {
            let _ = PostMessageW(Some(HWND(notify as *mut _)), WM_APP_PANEL_DATA, WPARAM(0), LPARAM(0));
        };
        f(&data, &post);
        post();
    });
}

/// Lê a lista aberta (redes ou aparelhos). `scan`: pede uma busca nova de redes, que leva uns segundos.
fn load_list(p: &Panel, notify: HWND, scan: bool) {
    if p.tab == TAB_DEVICES {
        in_background(p, notify, |data, _| {
            let v = vitral_system::btdevices::list();
            data.lock().unwrap().devices = Some(v);
        });
        return;
    }
    in_background(p, notify, move |data, post| {
        let v = vitral_system::wlan::list(scan);
        let more = scan && matches!(v, vitral_system::wlan::Listing::Networks(_));
        data.lock().unwrap().wifi = Some(v);
        if more {
            post();
            std::thread::sleep(Duration::from_secs(4));
            let v = vitral_system::wlan::list(false);
            data.lock().unwrap().wifi = Some(v);
        }
    });
}

/// Conecta à rede escolhida (ou desconecta, se for a atual).
fn connect_picked(p: &mut Panel, notify: HWND) {
    use vitral_system::wlan::{self, Failure, Security};
    let pick = p.pick.clone();
    let net = match &p.data.lock().unwrap().wifi {
        Some(wlan::Listing::Networks(v)) => v.iter().find(|n| Some(&n.raw) == pick.as_ref()).cloned(),
        _ => None,
    };
    let Some(net) = net else { return };
    if net.security == Security::Other && net.profile.is_none() && !net.connected {
        // Rede de empresa: quem sabe pedir o login é o Windows.
        open_uri("ms-availablenetworks:");
        return;
    }
    let ask = net.profile.is_none() && net.takes_password() && !net.connected;
    if ask && !wlan::valid_password(&p.edits[0].text) {
        p.data.lock().unwrap().note = Some("A senha do Wi-Fi tem pelo menos 8 letras ou números.");
        p.focus_edit = Some(0);
        return;
    }
    {
        let mut d = p.data.lock().unwrap();
        if d.busy.is_some() {
            return;
        }
        d.busy = Some(net.ssid.clone());
        d.note = None;
    }
    let password = p.edits[0].take();
    p.focus_edit = None;
    in_background(p, notify, move |data, _| {
        let note = if net.connected {
            (!wlan::disconnect(&net)).then_some("O Windows não deixou desconectar.")
        } else {
            match wlan::connect(&net, &password) {
                Ok(()) => None,
                Err(Failure::NotConnected) if ask => Some("Não conectou. Confira a senha e tente de novo."),
                Err(Failure::NotConnected) => Some("Não conectou. A rede pode estar longe ou com a senha trocada."),
                Err(Failure::Refused(e)) => {
                    log::warn!("wi-fi: o Windows recusou a conexão (erro {e})");
                    Some("O Windows não aceitou o pedido. Tente pela lista do Windows.")
                }
            }
        };
        log::info!("wi-fi: {} {}", if net.connected { "desconectar" } else { "conectar" }, if note.is_none() { "ok" } else { "falhou" });
        let v = wlan::list(false);
        let mut d = data.lock().unwrap();
        d.wifi = Some(v);
        d.busy = None;
        d.note = note;
    });
}

/// Conecta ou desconecta um fone ou caixa de som.
fn connect_device(p: &mut Panel, i: usize, notify: HWND) {
    let dev = {
        let mut d = p.data.lock().unwrap();
        let Some(dev) = d.devices.as_ref().and_then(|v| v.get(i)).cloned() else { return };
        if d.busy.is_some() {
            return;
        }
        d.busy = Some(dev.name.clone());
        d.note = None;
        dev
    };
    in_background(p, notify, move |data, _| {
        let ok = vitral_system::btdevices::set_connected(&dev, !dev.connected);
        log::info!("bluetooth: {} {}", if dev.connected { "desconectar" } else { "conectar" }, if ok { "ok" } else { "falhou" });
        let v = vitral_system::btdevices::list();
        let mut d = data.lock().unwrap();
        d.devices = Some(v);
        d.busy = None;
        d.note = (!ok).then_some("Não deu certo. O aparelho está ligado e por perto?");
    });
}

/// O que a central de controle mostra.
struct ControlView<'a> {
    radios: Option<Radios>,
    net: &'a NetState,
    bt_denied: bool,
    vol: Option<(f32, bool)>,
    bat: Option<(bool, u8)>,
    bright: Option<u32>,
    audio: &'a AudioView,
}

/// Central de controle: tudo de ajuste rápido num painel, no estilo dos celulares (feito à
/// nossa maneira). Em cima, um cartão com as quatro chaves dos rádios e as barras em pé do
/// brilho e do volume; no meio, bateria e saída de som; embaixo, mais chaves e atalhos.
fn draw_control(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, v: &ControlView) -> f32 {
    let pad = 14.0;
    let gap = 10.0;
    let mut y = pad;
    let top_h = 156.0;
    let half = (pw - pad * 2.0 - gap) * 0.5;
    // Cartão dos rádios: 2 × 2 botões redondos com o nome embaixo.
    let card = rect(pad, y, half, top_h);
    c.white(0.09);
    c.fill_round(sr(c, card), c.s(26.0));
    let wifi_on = v.radios.and_then(|r| r.wifi);
    let bt = if v.bt_denied { None } else { v.radios.and_then(|r| r.bluetooth) };
    let radios: [(PHit, Option<bool>, &str, &str); 4] = [
        // Conectado: mostra o nome da rede no lugar de "Wi-Fi".
        (PHit::Wifi, wifi_on, glyph::WIFI, if v.net.kind == NetKind::Wifi && !v.net.name.is_empty() { v.net.name.as_str() } else { "Wi-Fi" }),
        (PHit::Bluetooth, bt, glyph::BLUETOOTH, "Bluetooth"),
        (PHit::Airplane, Some(false), "\u{E709}", "Modo avião"),
        (PHit::Hotspot, Some(false), "\u{E88A}", "Ponto de acesso"),
    ];
    let (cw, rh) = (half / 2.0, top_h / 2.0);
    for (k, (id, on, g, title)) in radios.iter().enumerate() {
        let (col, row) = ((k % 2) as f32, (k / 2) as f32);
        let d = 46.0;
        let r = rect(card.left + col * cw + (cw - d) * 0.5, card.top + row * rh + 8.0, d, d);
        round_toggle(c, r, if *on == Some(false) && matches!(id, PHit::Airplane | PHit::Hotspot) { None } else { *on }, hover == Some(*id), g);
        c.white(0.75);
        text::draw(c.d2d, &c.fonts.tiny_center, c.brush, title, sr(c, rect(card.left + col * cw + 2.0, r.bottom + 3.0, cw - 4.0, 14.0)));
        hits.push((*id, r));
    }
    // Barras em pé: brilho (se o monitor deixar) e volume.
    let (lv, muted) = v.vol.unwrap_or((0.0, false));
    let bx = pad + half + gap;
    let bw = (half - gap) * 0.5;
    match v.bright {
        Some(b) => {
            let br = rect(bx, y, bw, top_h);
            tall_slider(c, br, b as f32 / 100.0, glyph::BRIGHTNESS, false);
            hits.push((PHit::Brightness, br));
            let vr = rect(bx + bw + gap, y, bw, top_h);
            tall_slider(c, vr, if muted { 0.0 } else { lv }, if muted { glyph::MUTE } else { glyph::VOLUME }, muted);
            hits.push((PHit::Volume, vr));
        }
        None => {
            // Estreita (em pé) e no meio, para ser arrastada para cima e para baixo.
            let vr = rect(bx + (half - bw) * 0.5, y, bw, top_h);
            tall_slider(c, vr, if muted { 0.0 } else { lv }, if muted { glyph::MUTE } else { glyph::VOLUME }, muted);
            hits.push((PHit::Volume, vr));
        }
    }
    y += top_h + gap;
    // Microfone, logo abaixo do volume.
    if let Some(m) = v.audio.mic {
        draw_mic(c, rect(pad, y, pw - pad * 2.0, MIC_H), hits, hover, m);
        y += MIC_H + gap;
    }
    // Bateria e saída de som em blocos largos.
    let (bt_title, bt_sub) = match v.bat {
        Some((charging, pct)) => (format!("{pct}%"), vitral_core::i18n::tr(if charging { "Carregando" } else { "Na bateria" }).into_owned()),
        None => (vitral_core::i18n::tr("Energia e suspensão").into_owned(), String::new()),
    };
    let r = rect(pad, y, half, 62.0);
    wide_tile(c, r, Some(false), hover == Some(PHit::PowerSettings), "\u{E7E8}", &bt_title, &bt_sub);
    hits.push((PHit::PowerSettings, r));
    let out = v.audio.outputs.iter().find(|o| o.default);
    let out_name = out.map_or_else(|| vitral_core::i18n::tr("Saída de som").into_owned(), |o| o.name.clone());
    let low = out.map(|o| o.full.to_lowercase()).unwrap_or_default();
    let og = if ["fone", "headphone", "headset", "buds", "airpods"].iter().any(|k| low.contains(k)) { glyph::HEADPHONE } else { glyph::VOLUME };
    let r = rect(pad + half + gap, y, half, 62.0);
    wide_tile(c, r, Some(false), hover == Some(PHit::SoundSettings), og, &out_name, &vitral_core::i18n::tr("Saída de som"));
    hits.push((PHit::SoundSettings, r));
    y += 62.0 + 14.0;
    // Mais chaves: projetar, VPN, mudo e economia de energia.
    let more: [(PHit, Option<bool>, &str, &str); 4] = [
        (PHit::Cast, None, "\u{EC15}", "Projetar"),
        (PHit::Vpn, None, "\u{E705}", "VPN"),
        (PHit::Mute, Some(muted), if muted { glyph::MUTE } else { glyph::VOLUME }, "Mudo"),
        (PHit::Power, None, "\u{EC48}", "Economia"),
    ];
    let cw = (pw - pad * 2.0) / 4.0;
    for (k, (id, on, g, title)) in more.iter().enumerate() {
        let d = 50.0;
        let r = rect(pad + k as f32 * cw + (cw - d) * 0.5, y, d, d);
        round_toggle(c, r, *on, hover == Some(*id), g);
        c.white(0.8);
        text::draw(c.d2d, &c.fonts.small_center, c.brush, title, sr(c, rect(pad + k as f32 * cw, y + d + 5.0, cw, 15.0)));
        hits.push((*id, r));
    }
    y += 50.0 + 5.0 + 15.0 + 14.0;
    let lw = (pw - pad * 2.0 - 8.0) / 2.0;
    for (k, (id, label)) in [(PHit::Networks, "Redes Wi-Fi"), (PHit::Devices, "Aparelhos Bluetooth"), (PHit::Mixer, "Som"), (PHit::WinSettings, "Configurações")].into_iter().enumerate() {
        let r = rect(pad + (k % 2) as f32 * (lw + 8.0), y + (k / 2) as f32 * 40.0, lw, 32.0);
        pill_link(c, r, hover == Some(id), label);
        hits.push((id, r));
    }
    y + 72.0 + pad
}

/// Fundo claro dos itens ligados (como um interruptor aceso).
fn lit(c: &Ctx, a: f32) {
    c.color(0.96, 0.96, 0.97, a);
}

/// Cor dos ícones sobre o fundo claro: a cor de destaque, ou azul se o destaque for claro demais.
fn lit_icon(c: &Ctx) {
    let (r, g, b) = crate::appearance::accent();
    if 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.6 {
        c.color(0.16, 0.47, 0.96, 1.0);
    } else {
        c.color(r, g, b, 1.0);
    }
}

fn ink(c: &Ctx, a: f32) {
    c.color(0.08, 0.09, 0.11, a);
}

/// Bloco largo arredondado: ícone à esquerda, nome em negrito e a situação embaixo.
fn wide_tile(c: &Ctx, r: D2D_RECT_F, on: Option<bool>, hover: bool, g: &str, title: &str, sub: &str) {
    let h = r.bottom - r.top;
    let lv = crate::hoverfx::level(&r, hover);
    if on == Some(true) {
        lit(c, 0.9 + 0.1 * lv);
    } else {
        c.white(0.11 + 0.07 * lv);
    }
    c.fill_round(sr(c, r), c.s(h * 0.42));
    if on == Some(true) {
        lit_icon(c);
    } else {
        c.white(if on.is_some() { 0.95 } else { 0.45 });
    }
    text::draw(c.d2d, &c.fonts.icon_big, c.brush, g, sr(c, rect(r.left + 12.0, r.top + h * 0.5 - 15.0, 30.0, 30.0)));
    let tx = r.left + 50.0;
    let tw = r.right - tx - 10.0;
    if on == Some(true) { ink(c, 0.95) } else { c.white(0.95) }
    text::draw(c.d2d, &c.fonts.title, c.brush, title, sr(c, rect(tx, r.top + h * 0.5 - 19.0, tw, 20.0)));
    if on == Some(true) { ink(c, 0.6) } else { c.white(0.6) }
    text::draw(c.d2d, &c.fonts.small, c.brush, sub, sr(c, rect(tx, r.top + h * 0.5 + 2.0, tw, 16.0)));
}

/// Botão redondo (aceso = claro com o ícone colorido).
fn round_toggle(c: &Ctx, r: D2D_RECT_F, on: Option<bool>, hover: bool, g: &str) {
    let d = r.right - r.left;
    let lv = crate::hoverfx::level(&r, hover);
    if on == Some(true) {
        lit(c, 0.9 + 0.1 * lv);
    } else {
        c.white(0.13 + 0.09 * lv);
    }
    c.fill_round(sr(c, r), c.s(d * 0.5));
    if on == Some(true) { lit_icon(c) } else { c.white(0.95) }
    text::draw(c.d2d, &c.fonts.icon_big, c.brush, g, sr(c, r));
}

/// Botão em forma de pílula (cantos totalmente redondos).
fn pill_link(c: &Ctx, r: D2D_RECT_F, hover: bool, label: &str) {
    c.white(crate::hoverfx::mix(&r, hover, 0.1, 0.2));
    c.fill_round(sr(c, r), c.s((r.bottom - r.top) * 0.5));
    c.white(0.9);
    text::draw(c.d2d, &c.fonts.button, c.brush, label, sr(c, r));
}

/// Barra vertical grossa (como a do celular): enche de baixo para cima, ícone embaixo.
fn tall_slider(c: &Ctx, r: D2D_RECT_F, v: f32, g: &str, dim: bool) {
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let rad = c.s(w * 0.36);
    c.white(0.12);
    c.fill_round(sr(c, r), rad);
    let fh = h * v.clamp(0.0, 1.0);
    if fh > 0.5 {
        unsafe {
            c.d2d.PushAxisAlignedClip(&sr(c, rect(r.left, r.bottom - fh, w, fh)), windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        lit(c, if dim { 0.45 } else { 0.95 });
        c.fill_round(sr(c, r), rad);
        unsafe {
            c.d2d.PopAxisAlignedClip();
        }
    }
    let ir = rect(r.left, r.bottom - 44.0, w, 34.0);
    if fh > 30.0 && !dim { lit_icon(c) } else { c.white(0.9) }
    text::draw(c.d2d, &c.fonts.icon_big, c.brush, g, sr(c, ir));
}

/// Painel do som: volume, saídas e volume de cada programa.
fn draw_sound(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, vol: Option<(f32, bool)>, audio: &AudioView) -> f32 {
    let pad = 14.0;
    let y = pad;
    let (v, muted) = vol.unwrap_or((0.0, false));
    let top_h = 150.0;
    let bar_w = 74.0;
    // À direita: a barra vertical do volume (arraste para cima e para baixo).
    let bar = rect(pw - pad - bar_w, y, bar_w, top_h);
    let vg = if muted { glyph::MUTE } else { glyph::VOLUME };
    tall_slider(c, bar, if muted { 0.0 } else { v }, vg, muted);
    hits.push((PHit::Volume, bar));
    // À esquerda: cartão com a saída de som atual, o nível e o botão de mudo.
    let card = rect(pad, y, pw - pad * 2.0 - bar_w - 10.0, top_h);
    c.white(0.09);
    c.fill_round(sr(c, card), c.s(26.0));
    let out = audio.outputs.iter().find(|o| o.default);
    let name = out.map_or_else(|| vitral_core::i18n::tr("Saída de som").into_owned(), |o| o.name.clone());
    let low = out.map(|o| o.full.to_lowercase()).unwrap_or_default();
    let og = if ["fone", "headphone", "headset", "buds", "airpods"].iter().any(|k| low.contains(k)) { glyph::HEADPHONE } else { glyph::VOLUME };
    let ic = rect(card.left + 14.0, card.top + 14.0, 40.0, 40.0);
    lit(c, 0.95);
    c.fill_round(sr(c, ic), c.s(20.0));
    lit_icon(c);
    text::draw(c.d2d, &c.fonts.icon, c.brush, og, sr(c, ic));
    let tw = card.right - card.left - 28.0;
    c.white(0.95);
    text::draw(c.d2d, &c.fonts.title, c.brush, &name, sr(c, rect(card.left + 14.0, card.top + 62.0, tw, 20.0)));
    c.white(0.55);
    text::draw(c.d2d, &c.fonts.small, c.brush, "Saída de som", sr(c, rect(card.left + 14.0, card.top + 82.0, tw, 16.0)));
    let mr = rect(card.left + 12.0, card.bottom - 46.0, 36.0, 36.0);
    round_toggle(c, mr, Some(muted), hover == Some(PHit::Mute), if muted { glyph::MUTE } else { glyph::VOLUME });
    hits.push((PHit::Mute, mr));
    c.white(0.9);
    text::draw(c.d2d, &c.fonts.title_right, c.brush, &if muted { vitral_core::i18n::tr("Mudo").into_owned() } else { format!("{:.0}%", v * 100.0) }, sr(c, rect(card.right - 90.0, card.bottom - 42.0, 76.0, 28.0)));
    let mut y = y + top_h + 14.0;
    if let Some(m) = audio.mic {
        draw_mic(c, rect(pad, y - 4.0, pw - pad * 2.0, MIC_H), hits, hover, m);
        y += MIC_H + 6.0;
    }
    draw_audio(c, pw, pad, y, hits, hover, audio) - 10.0 + pad
}

/// Painel da energia: cartão da bateria à esquerda, barra vertical do brilho à direita
/// (mesmo estilo dos painéis do Wi-Fi e do som) e os atalhos em pílulas embaixo.
fn draw_power(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, bat: Option<(bool, u8)>, bright: Option<u32>) -> f32 {
    let pad = 14.0;
    let mut y = pad;
    let top_h = 150.0;
    let bar_w = 74.0;
    let mut card_right = pw - pad;
    if let Some(b) = bright {
        let bar = rect(pw - pad - bar_w, y, bar_w, top_h);
        tall_slider(c, bar, b as f32 / 100.0, glyph::BRIGHTNESS, false);
        hits.push((PHit::Brightness, bar));
        card_right = bar.left - 10.0;
    }
    let card = rect(pad, y, card_right - pad, top_h);
    c.white(0.09);
    c.fill_round(sr(c, card), c.s(26.0));
    let tw = card.right - card.left - 28.0;
    match bat {
        Some((charging, pct)) => {
            let low = pct <= 20 && !charging;
            let col = if low { (1.0, 0.36, 0.32) } else if charging { (0.35, 0.85, 0.45) } else { (1.0, 1.0, 1.0) };
            draw::battery_icon(c, c.s(card.left + 16.0), c.s(card.top + 30.0), pct as f32 / 100.0, col, charging);
            // Porcentagem grande, como no celular.
            c.white(0.97);
            text::draw(c.d2d, &c.fonts.big, c.brush, &format!("{pct}%"), sr(c, rect(card.left + 14.0, card.top + 46.0, tw, 50.0)));
            if low { c.color(1.0, 0.45, 0.4, 0.95) } else if charging { c.color(0.45, 0.9, 0.55, 0.95) } else { c.white(0.55) }
            text::draw(c.d2d, &c.fonts.small, c.brush, if charging { "Carregando" } else { "Na bateria" }, sr(c, rect(card.left + 14.0, card.top + 98.0, tw, 16.0)));
            // Barrinha do nível no pé do cartão.
            let lb = rect(card.left + 14.0, card.bottom - 22.0, tw, 6.0);
            c.white(0.12);
            c.fill_round(sr(c, lb), c.s(3.0));
            c.color(col.0, col.1, col.2, 0.9);
            c.fill_round(sr(c, rect(lb.left, lb.top, (tw * pct as f32 / 100.0).max(6.0), 6.0)), c.s(3.0));
        }
        None => {
            let ic = rect(card.left + 14.0, card.top + 14.0, 40.0, 40.0);
            lit(c, 0.95);
            c.fill_round(sr(c, ic), c.s(20.0));
            lit_icon(c);
            text::draw(c.d2d, &c.fonts.icon, c.brush, "\u{E7E8}", sr(c, ic));
            c.white(0.95);
            text::draw(c.d2d, &c.fonts.title, c.brush, "Energia e suspensão", sr(c, rect(card.left + 14.0, card.top + 62.0, tw, 20.0)));
        }
    }
    y += top_h + 14.0;
    let lw = (pw - pad * 2.0 - 8.0) * 0.5;
    for (k, (id, label)) in [(PHit::Power, "Economia de energia"), (PHit::PowerSettings, "Energia e suspensão")].into_iter().enumerate() {
        let r = rect(pad + k as f32 * (lw + 8.0), y, lw, 34.0);
        pill_link(c, r, hover == Some(id), label);
        hits.push((id, r));
    }
    y + 34.0 + pad
}

/// Grade do mês. Devolve onde a parte de baixo (clima e agenda) começa.
fn draw_calendar(c: &Ctx, pw: f32, hits: &mut Vec<(PHit, D2D_RECT_F)>, hover: Option<PHit>, month_off: i32, sel: Option<i64>, prod: Option<&Prod>) -> f32 {
    let t = now_local();
    let total = t.wYear as i32 * 12 + (t.wMonth as i32 - 1) + month_off;
    let (y, m) = (total.div_euclid(12), total.rem_euclid(12) + 1);
    let pad = 14.0;
    // Cabeçalho.
    let title = vitral_core::i18n::month_year(m as u32, y);
    let r = rect(pad, pad, pw - pad * 2.0 - 98.0, 28.0);
    c.white(0.95);
    text::draw(c.d2d, &c.fonts.title, c.brush, &title, sr(c, r));
    hits.push((PHit::Today, r));
    for (k, (id, g)) in [(PHit::PrevMonth, glyph::LEFT), (PHit::NextMonth, glyph::RIGHT)].into_iter().enumerate() {
        let r = rect(pw - pad - 60.0 + k as f32 * 32.0, pad, 28.0, 28.0);
        {
            let a = crate::hoverfx::mix(&r, hover == Some(id), 0.0, 0.15);
            if a > 0.002 {
                c.white(a);
                c.fill_round(sr(c, r), c.s(8.0));
            }
        }
        c.white(0.85);
        text::draw(c.d2d, &c.fonts.icon, c.brush, g, sr(c, r));
        hits.push((id, r));
    }
    let cw = (pw - pad * 2.0) / 7.0;
    let mut yy = pad + 36.0;
    c.white(0.5);
    for (i, d) in (0..7).map(vitral_core::i18n::weekday_letter).enumerate() {
        text::draw(c.d2d, &c.fonts.body_center, c.brush, d, sr(c, rect(pad + i as f32 * cw, yy, cw, 20.0)));
    }
    yy += 24.0;
    let first = weekday(y, m, 1);
    let n = days_in_month(y, m);
    let day0 = vitral_productivity::time::days_from_civil(y, m as u32, 1);
    let today = prod::now_min().div_euclid(1440);
    let sel = sel.unwrap_or(today);
    let busy = prodpanel::busy_days(prod, day0, n as i64);
    for d in 1..=n {
        let cell = first + d - 1;
        let (col, row) = (cell % 7, cell / 7);
        let r = rect(pad + col as f32 * cw, yy + row as f32 * 32.0, cw, 30.0);
        let dn = day0 + d as i64 - 1;
        let cx = (r.left + r.right) * 0.5;
        if dn == today {
            c.accent(0.95);
            c.fill_round(sr(c, rect(cx - 14.0, r.top + 1.0, 28.0, 28.0)), c.s(14.0));
        } else if dn == sel {
            c.white(0.2);
            c.fill_round(sr(c, rect(cx - 14.0, r.top + 1.0, 28.0, 28.0)), c.s(14.0));
        } else if hover == Some(PHit::Day(dn)) {
            c.white(0.1);
            c.fill_round(sr(c, rect(cx - 14.0, r.top + 1.0, 28.0, 28.0)), c.s(14.0));
        }
        if dn == today {
            c.on_accent(1.0);
        } else {
            c.white(if col == 0 { 0.55 } else { 0.88 });
        }
        text::draw(c.d2d, &c.fonts.body_center, c.brush, &d.to_string(), sr(c, rect(r.left, r.top - 2.0, cw, 30.0)));
        if busy.contains(&dn) {
            if dn == today {
                c.white(0.95);
            } else {
                c.accent(1.0);
            }
            c.fill_round(sr(c, rect(cx - 2.0, r.top + 23.0, 4.0, 4.0)), c.s(2.0));
        }
        hits.push((PHit::Day(dn), r));
    }
    yy + 6.0 * 32.0 + 4.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn itens_da_barra_guardam_a_ordem_e_aceitam_itens_novos() {
        let saved: Vec<String> = ["lixeira", "energia", "nao-existe", "lixeira"].iter().map(|s| s.to_string()).collect();
        let v = Item::ordered(&saved, &LEFT_ITEMS);
        assert_eq!(&v[..3], [Item::Trash, Item::Power, Item::Desktop]);
        assert_eq!(v.len(), LEFT_ITEMS.len());
        // Um item de um lado não aparece no outro.
        assert_eq!(Item::ordered(&saved, &RIGHT_ITEMS), RIGHT_ITEMS);
    }

    #[test]
    fn arrastar_troca_o_item_de_lugar() {
        let mut v = RIGHT_ITEMS.to_vec();
        move_item(&mut v, Item::Battery, Some(Item::Net), Some(Item::Lang));
        assert_eq!(v, [Item::Battery, Item::Net, Item::Control, Item::Volume, Item::Lang]);
        move_item(&mut v, Item::Battery, None, Some(Item::Volume));
        assert_eq!(v, [Item::Net, Item::Control, Item::Volume, Item::Battery, Item::Lang]);
        // Item de outro lado: nada muda.
        move_item(&mut v, Item::Trash, None, None);
        assert_eq!(v.len(), 5);
    }

    #[test]
    fn modos_da_barra() {
        assert_eq!(BarMode::from_setting(None), BarMode::Reserve);
        for m in BarMode::ALL {
            assert_eq!(BarMode::from_setting(Some(m.key())), m);
            assert_eq!(m.next().next().next(), m);
        }
    }

    #[test]
    fn cada_item_tem_nome_proprio() {
        let mut k: Vec<_> = Item::TOGGLES.iter().map(|i| i.key()).collect();
        k.sort();
        k.dedup();
        assert_eq!(k.len(), Item::TOGGLES.len());
    }

    #[test]
    fn calendar_math() {
        assert_eq!(weekday(2026, 12, 10), 4); // quinta? 10/12/2026 é quinta-feira
        assert_eq!(weekday(2024, 1, 1), 1); // segunda
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);
    }

    #[test]
    fn bar_preserves_room_for_island_and_side_controls() {
        for width in [540.0, 800.0, 1080.0, 2560.0] {
            let (left, right) = bar_edges(width);
            assert!(left >= 111.0 && width - right >= 111.0);
            assert!(right - left >= 260.0);
            if width >= 800.0 {
                assert!(right - left >= 526.0);
            }
        }
    }
}
