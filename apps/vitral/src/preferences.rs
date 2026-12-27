//! Configurações nativas, no mesmo vidro do resto do Vitral (janela de vidro + Direct2D).
//! A janela manda comandos para o mesmo controlador dos menus (`WM_APP_PREFERENCE`).
//!
//! Organização: "Visão geral" e quatro seções (Aparência, Produtividade, Integrações, Sistema).
//! Busca no alto da lista (ou só começar a digitar), prévia do dock/ilha/barra nas páginas de
//! aparência, botão "Desfazer" (o app guarda o valor anterior de cada opção mudada enquanto a
//! janela está aberta) e uma etiqueta de consumo em cada opção que custa memória ou placa de vídeo.
//!
//! Teclado: setas escolhem, Enter/Espaço mudam, Tab troca entre a lista de páginas e as opções,
//! Ctrl+Tab/PgUp/PgDn trocam de página, Ctrl+F busca, Ctrl+Z desfaz, Esc limpa a busca ou fecha.

use std::cell::RefCell;
use std::time::Instant;

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint, ScreenToClient};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::w;

use vitral_glass::capture::Capture;
use vitral_glass::{Quality, ShapeRect};
use vitral_render::Gpu;

use crate::draw::{Ctx, rect};
use crate::glasswin::{GlassWin, panel_params};
use crate::text;
use vitral_core::i18n::tr;

pub const WM_APP_PREFERENCE: u32 = WM_APP + 47;
/// `wparam` de `WM_APP_PREFERENCE` quando a janela fechou sozinha (Esc ou X).
pub const CLOSED: usize = usize::MAX;
/// `wparam` de `WM_APP_PREFERENCE`: desfazer a última mudança.
pub const UNDO: usize = 4000;
const WM_MOUSE_LEAVE: u32 = 0x02A3;

// Medidas em DIP (multiplicadas pela escala do monitor).
const W: f32 = 920.0;
const H: f32 = 680.0;
const RADIUS: f32 = 24.0;
const SIDE: f32 = 230.0;
const CX: f32 = 252.0;
const ROWS_TOP: f32 = 104.0;
const ROW_H: f32 = 60.0;
const ROW_GAP: f32 = 8.0;
const PREVIEW_H: f32 = 138.0;
const OVERVIEW_H: f32 = 184.0;
const SEARCH_TOP: f32 = 74.0;
const SEARCH_H: f32 = 32.0;
const NAV_TOP: f32 = 116.0;
const NAV_BOTTOM: f32 = 42.0;
const TAB_H: f32 = 30.0;
const HEAD_H: f32 = 26.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    Contrast,
    Motion,
    Quality,
    Autostart,
    Shape,
    IslandPos,
    Size,
    IslandOpen,
    IslandActivities,
    IslandPriority,
    Slim,
    Lyrics,
    Dock,
    Magnify,
    DockSize,
    DockHide,
    DockEdge,
    DockKeys,
    Mini,
    Taskbar,
    Google,
    Bar,
    Floating,
    Stats,
    Tray,
    SearchKey,
    AltTab,
    Tile,
    GameOverlay,
    Browser,
    Converter,
    ExplorerApps,
    Assistant,
    AgentBoard,
    KeepAwake,
    AiUsage,
    Phone,
    UiSounds,
    TintIcons,
    MusicPulse,
    MusicColors,
    QuickLook,
    Explorer,
    ExplorerOpen,
    Welcome,
    PhonePair,
    PhoneKey,
    Wallpaper,
    WallpaperVideo,
    WallpaperBattery,
    Widgets,
    Notifications,
    NotifyOnly,
    Language,
    GlassDock,
    GlassBar,
    GlassIsland,
    GlassPanels,
    GlassWidgets,
    PrintVisible,
    Theme,
    Mode,
    Accent,
    NightLight,
    NightStrength,
    SunWindows,
    Usage,
    Export,
    Import,
    Flow,
    FlowNew,
    FlowRecipes,
    ClipAge,
    ClipIgnored,
    ClipImages,
    RestoreSettings,
    DeskOrganize,
    DeskDoubleClick,
    DeskMonitors,
    DeskRules,
    WinMonitors,
    DeskTemp,
    DeskEditGroups,
    DeskVirtual,
    TweakRefraction,
    TweakOpacity,
    TweakEdge,
    TweakShine,
    TweakGrain,
    TweakShadow,
    TweakCorners,
    AnimSpeed,
    AnimBounce,
    TweakReset,
    NetMonitor,
    TextExpander,
    TextExpanderEdit,
    RestartPart,
    UpdateCheck,
    WidgetClock,
    WidgetDate,
    WidgetWeather,
    WidgetWorld,
    WidgetCities,
    WidgetReminder,
    WidgetTasks,
    WidgetTimer,
    WidgetBatteries,
    WidgetSystem,
    WidgetMusic,
    WidgetPhoto,
    WidgetPhotoFolder,
    MagnifyStyle,
    DockAll,
    DockFall,
    Genie,
    Overview,
    IslandShow,
    DockNotices,
    GlassEngine,
    BarMode,
    BarDesktop,
    BarGear,
    BarPanel,
    BarTrash,
    BarSearch,
    BarPower,
    BarApp,
    BarDesks,
    BarFocus,
    BarNet,
    BarControl,
    BarVolume,
    BarBattery,
    BarLang,
    BarReset,
    MicNotice,
    DemoGenie,
    DemoOverview,
    DemoNotice,
    DemoSnow,
    DemoSearch,
    DemoControl,
}

/// Página das automações (regras e editor vêm do app, não da lista fixa).
pub const FLOW_PAGE: usize = 10;
/// `wparam` de `WM_APP_PREFERENCE` para o Flow: abrir a regra i, ligar/desligar a regra i,
/// mexer no campo j do editor, e o texto do aviso (`lparam` = `Box<String>`).
pub const FLOW_RULE: usize = 1000;
pub const FLOW_SWITCH: usize = 2000;
pub const FLOW_FIELD: usize = 3000;
pub const FLOW_TEXT: usize = 3999;

/// Uma linha montada pelo app (regra na lista ou campo do editor).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlowRow {
    pub title: String,
    pub hint: String,
    /// "Ligado"/"Desligado" vira chave; outro texto vira etiqueta; vazio, só a seta.
    pub value: String,
    /// Caixa de texto (o valor é o texto atual).
    pub text: bool,
}

/// Linha pronta para desenhar (fixa, do Flow ou resultado da busca).
struct RowView {
    post: usize,
    title: String,
    hint: String,
    value: String,
    switch: Option<usize>,
    text: bool,
    /// 0 = sem etiqueta, 1 = leve, 2 = médio, 3 = alto.
    impact: u8,
}

struct Row(Action, &'static str, &'static str);

/// O que aparece no alto da página, antes das opções.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Top {
    None,
    Overview,
    Dock,
    Island,
    Bar,
    Glass,
}

struct Page {
    name: &'static str,
    sub: &'static str,
    icon: &'static str,
    /// Seção na lista lateral ("" = sem título, só a Visão geral).
    section: &'static str,
    top: Top,
    rows: &'static [Row],
}

const ROW_LANGUAGE: Row = Row(Action::Language, "Idioma", "Português, English, Español, Français, Italiano, Русский, 日本語 ou 简体中文.");
const ROW_AUTOSTART: Row = Row(Action::Autostart, "Abrir com o Windows", "Inicia o VitralNT ao entrar na sua conta.");
const ROW_THEME: Row = Row(Action::Theme, "Tema", "Preto, Vidro, Vidro Líquido, Acrílico ou Suave.");
const ROW_MODE: Row = Row(Action::Mode, "Modo claro ou escuro", "Fixo, igual ao Windows ou seguindo o sol (claro de dia, escuro à noite).");
const ROW_DOCK: Row = Row(Action::Dock, "Mostrar o dock", "Exibe seus aplicativos fixados e janelas abertas.");
const ROW_BAR: Row = Row(Action::Bar, "Mostrar a barra superior", "Acessa som, rede, calendário e produtividade.");
const ROW_USAGE: Row = Row(Action::Usage, "Central de saúde", "Memória, CPU, histórico de 24 h, aberturas, erros, partes lentas e diagnóstico do vidro.");
const ROW_RESTART: Row = Row(Action::RestartPart, "Reiniciar uma parte", "Dock, barra, vidro, busca ou celular, sem fechar o resto.");
const ROW_QUALITY: Row = Row(Action::Quality, "Qualidade do vidro", "Ajusta a captura do fundo e o consumo.");
const ROW_MOTION: Row = Row(Action::Motion, "Movimento", "Reduz ampliações, saltos e transições.");
const ROW_GLASS_DOCK: Row = Row(Action::GlassDock, "Vidro ao vivo no dock", "Desligado: vidro fixo, sem ler o fundo da tela.");
const ROW_GLASS_BAR: Row = Row(Action::GlassBar, "Vidro ao vivo na barra superior", "Desligado: vidro fixo, sem ler o fundo da tela.");
const ROW_GLASS_ISLAND: Row = Row(Action::GlassIsland, "Vidro ao vivo na ilha", "Desligado: vidro fixo, sem ler o fundo da tela.");
const ROW_GLASS_PANELS: Row = Row(Action::GlassPanels, "Vidro ao vivo nos painéis e menus", "Calendário, som, rede, menus, busca e Alt+Tab.");
const ROW_PRINT: Row = Row(Action::PrintVisible, "Aparecer nos prints", "Troca para o vidro fixo para sair em prints e gravações.");
const ROW_SEARCH_KEY: Row = Row(Action::SearchKey, "Busca rápida", "Cada clique troca a combinação. As que outro programa já usa são puladas.");
const ROW_ALT_TAB: Row = Row(Action::AltTab, "Alt+Tab do VitralNT", "Troca de janela com miniaturas ao vivo.");
const ROW_TILE: Row = Row(Action::Tile, "Organizar janelas", "Usa Win+Alt com as setas para posicionar janelas.");
const ROW_GAME: Row = Row(Action::GameOverlay, "Faixa de jogos", "Ctrl+Alt+Shift+F · FPS, CPU e GPU.");
const ROW_BROWSER: Row = Row(Action::Browser, "Navegador rápido", "Ctrl+Alt+Shift+B · abre sobre a janela atual.");
const ROW_ASSISTANT: Row = Row(Action::Assistant, "Assistente", "Pergunte por texto ou voz: responde aqui ou abre no Google, Gemini, ChatGPT, Claude, DeepSeek, Duet, Dots ou Muse. O atalho aparece ao parar o mouse na bolinha da barra.");
const ROW_EXPLORER: Row = Row(Action::Explorer, "Explorador de arquivos", "Ctrl+Alt+E e as pastas do dock e da busca abrem no explorador do VitralNT, com abas. Desligado: no do Windows.");
const ROW_QUICKLOOK: Row = Row(Action::QuickLook, "Prévia rápida de arquivos", "Ctrl+Alt+P mostra a imagem, o PDF ou o vídeo selecionado no Explorer, sem abrir programa.");
const ROW_SOUNDS: Row = Row(Action::UiSounds, "Sons do vidro", "Um toque discreto ao abrir a ilha, fixar um app e soltar um ícone arrastado.");
const ROW_CONVERTER: Row = Row(Action::Converter, "Conversor de arquivos", "Ctrl+Alt+C, botão direito do Explorer ou soltar na ilha.");
const ROW_CLIP_AGE: Row = Row(Action::ClipAge, "Apagar cópias antigas", "O histórico esquece sozinho o que não foi fixado.");
const ROW_CLIP_IGNORED: Row = Row(Action::ClipIgnored, "Apps ignorados no histórico", "Ctrl+I numa cópia ignora o app. Clique para limpar a lista.");
const ROW_CLIP_IMAGES: Row = Row(Action::ClipImages, "Guardar imagens copiadas", "Prints e imagens também entram no histórico.");
const ROW_LYRICS: Row = Row(Action::Lyrics, "Letras sincronizadas", "Consulta o LRCLIB para a música atual.");
const ROW_NOTIFICATIONS: Row = Row(Action::Notifications, "Notificações na ilha", "Mostra na ilha os avisos dos apps (o texto não sai do PC).");
const ROW_EXPANDER: Row = Row(Action::TextExpander, "Expansor de texto", "Digite ;obg e vira \"Muito obrigado!\". Lê o teclado só enquanto ligado; nada é salvo.");
const ROW_UPDATE: Row = Row(Action::UpdateCheck, "Baseado no Vitral, de Thiago Oliveira", "Abre a página do projeto original no GitHub. O VitralNT é uma adaptação dele para o LiberNT, com a mesma licença GPL 3.0.");
const ROW_NET: Row = Row(Action::NetMonitor, "Avisar quando a internet cair", "O Windows avisa quando a conexão cai ou volta; sem gastar dados.");
const ROW_PHONE: Row = Row(Action::Phone, "Conexão com o celular", "Desligada, a porta fica fechada e não gasta memória.");
const ROW_DESK_MONITORS: Row = Row(Action::DeskMonitors, "Ícones no lugar ao reconectar monitores", "Guarda o arranjo de cada combinação de monitores e devolve quando ela volta.");
const ROW_WIN_MONITORS: Row = Row(Action::WinMonitors, "Janelas no lugar ao reconectar monitores", "Quando um monitor volta, cada janela volta para onde estava nele.");
const ROW_MINI: Row = Row(Action::Mini, "Mini dock no topo", "Deixa os ícones pequenos visíveis em tela cheia compatível.");
const ROW_WIDGETS: Row = Row(Action::Widgets, "Widgets na área de trabalho", "Liga os widgets atrás dos ícones. Escolha quais na página Widgets.");
const ROW_DOCK_ALL: Row = Row(Action::DockAll, "Um dock em cada monitor", "Tamanho, posição e ocultar podem ser só daquele monitor: botão direito no dock dele.");
const ROW_OVERVIEW: Row = Row(Action::Overview, "Visão das janelas", "Ctrl+Alt+J mostra todas as janelas e áreas de trabalho de uma vez.");
const ROW_GLASS_ENGINE: Row = Row(Action::GlassEngine, "Motor do vidro", "Com refração: entorta o fundo e lê a tela. Leve: só desfoca, sem ler a tela.");
const ROW_PHONE_PAIR: Row = Row(Action::PhonePair, "QR Code para conectar", "Aponte a câmera do celular; tudo vai cifrado.");
const ROW_BATTERY: Row = Row(Action::WallpaperBattery, "Pausar na bateria", "Fora da tomada, o papel de parede animado fica parado para poupar bateria.");

const PAGES: [Page; 22] = [
    Page {
        name: "Visão geral",
        sub: "O essencial e quanto o VitralNT está usando agora.",
        icon: "\u{E80F}",
        section: "",
        top: Top::Overview,
        rows: &[ROW_LANGUAGE, ROW_AUTOSTART, ROW_THEME, ROW_MODE, ROW_DOCK, ROW_BAR, ROW_USAGE],
    },
    Page {
        name: "Conheça",
        sub: "Veja cada recurso funcionando. Nada aqui muda as suas opções.",
        icon: "\u{E82F}",
        section: "",
        top: Top::None,
        rows: &[
            Row(Action::DemoGenie, "Janela entrando no dock", "Minimiza a sua janela mais recente e a traz de volta."),
            Row(Action::DemoOverview, "Todas as janelas de uma vez", "Clique numa janela para ir até ela. Esc fecha."),
            Row(Action::DemoNotice, "Aviso de exemplo", "Aparece na ilha ou, com ela escondida, em cima do dock."),
            Row(Action::DemoSnow, "Neve no dock", "Cai por 10 segundos."),
            Row(Action::DemoSearch, "Busca rápida", "Apps, arquivos, contas e comandos no mesmo lugar."),
            Row(Action::DemoControl, "Central de controle", "Rede, som e brilho num painel só."),
            ROW_PHONE_PAIR,
        ],
    },
    // ---------- Aparência ----------
    Page {
        name: "Dock",
        sub: "Aplicativos, miniaturas e bordas da tela.",
        icon: "\u{E8A9}",
        section: "Aparência",
        top: Top::Dock,
        rows: &[
            ROW_DOCK,
            Row(Action::Magnify, "Ampliar os ícones", "Amplia suavemente os apps perto do ponteiro."),
            Row(Action::MagnifyStyle, "Jeito de ampliar", "Em onda, abrindo espaço entre os vizinhos, ou no lugar, sem mover os outros ícones."),
            Row(Action::DockSize, "Tamanho dos ícones", "Controla o quanto o dock ocupa na tela."),
            Row(Action::DockHide, "Ocultar o dock", "A última linha da tela revela o dock oculto."),
            Row(Action::DockEdge, "Posição do dock", "Embaixo, nas laterais ou em cima; como dock ou barra inteira."),
            ROW_DOCK_ALL,
            Row(Action::Genie, "Janelas entram no dock", "Minimizar pelo dock faz a janela escorrer até o ícone. Clicar de novo a traz de volta."),
            Row(Action::DockKeys, "Alt+1 a Alt+9 abrem os apps", "O número é a posição do app no dock. Apertar de novo alterna as janelas dele."),
            Row(Action::TintIcons, "Ícones tingidos", "Pinta os ícones do dock na cor de destaque, para tudo combinar."),
            Row(Action::MusicPulse, "Pulsar com a música", "O ícone do app que está tocando pulsa de leve no ritmo da música."),
            Row(Action::MusicColors, "Cores da música", "Enquanto toca, o dock e a Central de controle ganham um tom leve da capa."),
            Row(Action::DockFall, "Neve ou chuva no dock", "Cai e se junta em cima do dock. Para em jogos e na economia de bateria."),
            Row(Action::ExplorerApps, "Botão direito do Explorer", "Põe qualquer programa, até os portáteis, nos apps do VitralNT ou no dock."),
            ROW_MINI,
            Row(Action::Taskbar, "Esconder a barra do Windows", "Ctrl+Alt+Shift+F12 devolve a barra do Windows."),
        ],
    },
    Page {
        name: "Ilha dinâmica",
        sub: "Música, avisos e o que aparece no topo.",
        icon: "\u{E8D6}",
        section: "Aparência",
        top: Top::Island,
        rows: &[
            Row(Action::IslandShow, "Mostrar a ilha", "Escondida, ela não desenha nada; os avisos vão para cima do dock."),
            Row(Action::DockNotices, "Avisos em cima do dock", "Com a ilha escondida: volume, notificações e temporizadores acima do dock."),
            Row(Action::Size, "Tamanho", "Ajusta a escala da ilha em relação ao monitor."),
            Row(Action::Shape, "Formato", "Notch colado no topo (padrão) ou ilha flutuante."),
            Row(Action::IslandPos, "Posição da ilha", "No meio do topo, nos cantos ou nas laterais da tela."),
            Row(Action::IslandOpen, "Abrir a ilha", "Escolha entre passar o mouse e clicar."),
            Row(Action::IslandActivities, "Atividades na ilha", "Cópias, instalações, downloads, pendrives e bateria dos periféricos."),
            Row(Action::IslandPriority, "Prioridade das atividades", "O que aparece primeiro. Shift + rodinha troca; botão do meio fixa."),
            Row(Action::Slim, "Ilha discreta", "Mostra uma linha quando não há nada acontecendo."),
            ROW_LYRICS,
            ROW_NOTIFICATIONS,
            Row(Action::MicNotice, "Avisar quando um app usar o microfone", "Mostra na ilha o nome e o ícone do app que abriu o microfone."),
            Row(Action::NotifyOnly, "Só na ilha", "Tira da tela os balões e o aviso de volume do Windows; continuam na central de notificações."),
        ],
    },
    Page {
        name: "Barra superior",
        sub: "Controles flutuantes nas laterais da ilha.",
        icon: "\u{E7C4}",
        section: "Aparência",
        top: Top::Bar,
        rows: &[
            ROW_BAR,
            Row(Action::Floating, "Grupos flutuantes", "Separa os ícones em cápsulas com espaço entre elas."),
            Row(Action::Stats, "Mostrar CPU e memória", "Adiciona os indicadores do sistema na barra."),
            Row(Action::BarMode, "Espaço na tela", "Reservar um espaço só dela, ficar por cima das janelas ou sumir sozinha até o mouse encostar no topo."),
            Row(Action::Tray, "Ícones do Windows", "Inclui a área de notificação do sistema na barra."),
            Row(Action::BarDesktop, "Área de trabalho", "A casinha: um clique mostra a área de trabalho."),
            Row(Action::BarGear, "Configurações do VitralNT", "A engrenagem. Escondida, use o botão direito da barra."),
            Row(Action::BarPanel, "Painel de Controle do Windows", "A chave inglesa à esquerda. Não é a central de controle, que fica à direita."),
            Row(Action::BarTrash, "Lixeira", "Abre a Lixeira; com um pontinho quando tem algo dentro."),
            Row(Action::BarSearch, "Busca rápida", "A lupa: apps, arquivos e contas."),
            Row(Action::BarPower, "Botão de energia", "Desligar, reiniciar, suspender e bloquear."),
            Row(Action::BarApp, "Nome do programa em uso", "O título ao lado dos ícones da esquerda."),
            Row(Action::BarDesks, "Números das áreas de trabalho", "Aparecem quando há mais de uma área."),
            Row(Action::BarFocus, "Foco e produtividade", "Pomodoro, tarefas, notas e lembretes."),
            Row(Action::BarNet, "Rede", "Wi-Fi e Bluetooth."),
            Row(Action::BarControl, "Central de controle", "Rede, som, brilho e microfone num painel só."),
            Row(Action::BarVolume, "Volume", "Som, saídas e volume de cada programa."),
            Row(Action::BarBattery, "Bateria", "A porcentagem e o painel de energia."),
            Row(Action::BarLang, "Idioma do teclado", "Só aparece com mais de um teclado instalado."),
            Row(Action::BarReset, "Itens e ordem de fábrica", "Mostra tudo de novo. Para mudar a ordem, arraste os ícones na própria barra."),
        ],
    },
    Page {
        name: "Vidro e efeitos",
        sub: "Vidro ao vivo, ajustes finos e animações. Mude e veja na hora.",
        icon: "\u{E81E}",
        section: "Aparência",
        top: Top::Glass,
        rows: &[
            ROW_QUALITY,
            ROW_GLASS_ENGINE,
            ROW_GLASS_DOCK,
            ROW_GLASS_BAR,
            ROW_GLASS_ISLAND,
            ROW_GLASS_PANELS,
            Row(Action::GlassWidgets, "Cartão de vidro nos widgets", "Desligado: só o texto sobre o papel de parede."),
            ROW_PRINT,
            Row(Action::TweakRefraction, "Refração", "Quanto o vidro entorta o fundo nas bordas."),
            Row(Action::TweakOpacity, "Transparência", "Quanto da cor do tema cobre o fundo."),
            Row(Action::TweakEdge, "Borda", "O brilho fino em volta do vidro."),
            Row(Action::TweakShine, "Reflexos", "As duas luzes e o reflexo que segue o mouse."),
            Row(Action::TweakGrain, "Granulação", "Textura de grão, como vidro jateado."),
            Row(Action::TweakShadow, "Sombras", "A sombra embaixo do dock, da barra e dos painéis."),
            Row(Action::TweakCorners, "Cantos", "Mais retos ou mais arredondados."),
            Row(Action::AnimSpeed, "Velocidade das animações", "Abrir, fechar, ampliar e deslizar."),
            Row(Action::AnimBounce, "Elasticidade", "Quanto as animações passam do ponto e voltam."),
            ROW_MOTION,
            ROW_SOUNDS,
            Row(Action::TweakReset, "Voltar ao padrão", "Desfaz os ajustes finos: refração, borda, reflexos, cantos e animações."),
        ],
    },
    Page {
        name: "Temas",
        sub: "Cores, claro ou escuro e contraste.",
        icon: "\u{E790}",
        section: "Aparência",
        top: Top::Glass,
        rows: &[
            ROW_THEME,
            ROW_MODE,
            Row(Action::Accent, "Cor de destaque", "Tirada do papel de parede ou a do Windows."),
            Row(Action::Contrast, "Contraste", "Reforça o fundo e as bordas para facilitar a leitura."),
            Row(Action::SunWindows, "Trocar também o tema do Windows", "No modo \"segue o sol\", os apps e o Windows ficam claros de dia e escuros à noite."),
            Row(Action::NightLight, "Luz noturna", "Cores mais quentes à noite para cansar menos a vista. Entra e sai aos poucos no pôr e no nascer do sol."),
            Row(Action::NightStrength, "Força da luz noturna", "Suave, média ou forte. Alguns monitores aceitam só a suave."),
        ],
    },
    Page {
        name: "Área de trabalho",
        sub: "Papel de parede, widgets e a organização dos ícones.",
        icon: "\u{E7F4}",
        section: "Aparência",
        top: Top::None,
        rows: &[
            Row(Action::Wallpaper, "Papel de parede animado", "Cinco cenas ao vivo ou um vídeo seu, atrás dos ícones. Pausa sozinho quando uma janela cobre a tela."),
            Row(Action::WallpaperVideo, "Vídeo do papel de parede", "Mudo e em repetição; pausa quando uma janela cobre a tela."),
            ROW_BATTERY,
            ROW_WIDGETS,
            Row(Action::DeskOrganize, "Organizar os ícones por tipo", "Pastas, atalhos, documentos, imagens... em colunas. \"voltar ícones\" na busca desfaz."),
            Row(Action::DeskDoubleClick, "Clique duplo esconde os ícones", "Num espaço vazio da área de trabalho; outro clique duplo mostra de novo."),
            Row(Action::DeskRules, "Arquivos novos vão para o grupo do tipo deles", "Um .pdf novo vai para Documentos, uma foto para Imagens. Precisa dos grupos (organizar)."),
            Row(Action::DeskTemp, "Área temporária", "Pasta na área de trabalho: o que ficar lá mais de 7 dias vai para a Lixeira."),
            Row(Action::DeskEditGroups, "Mover ou mudar o tamanho dos grupos", "Arraste os grupos e as bordas; os ícones de dentro vão junto. Esc termina."),
            Row(Action::DeskVirtual, "Novo grupo virtual", "Painel de atalhos para programas e pastas de qualquer lugar. Arraste para dentro."),
        ],
    },
    Page {
        name: "Widgets",
        sub: "Escolha o que aparece na área de trabalho, atrás dos ícones.",
        icon: "\u{E8A1}",
        section: "Aparência",
        top: Top::None,
        rows: &[
            ROW_WIDGETS,
            Row(Action::WidgetClock, "Relógio", "A hora grande no alto."),
            Row(Action::WidgetDate, "Data", "O dia da semana e a data."),
            Row(Action::WidgetWeather, "Clima", "Temperatura e tempo agora (precisa do clima ligado na barra)."),
            Row(Action::WidgetWorld, "Relógio mundial", "A hora em outras cidades."),
            Row(Action::WidgetCities, "Cidades do relógio mundial", "Escolha até 4 cidades."),
            Row(Action::WidgetReminder, "Próximo lembrete", "O próximo aviso marcado e quando ele toca."),
            Row(Action::WidgetTasks, "Tarefas", "Quantas estão abertas e a que você está fazendo."),
            Row(Action::WidgetTimer, "Temporizador", "Quando o temporizador ou o Pomodoro termina."),
            Row(Action::WidgetBatteries, "Baterias", "Do notebook, dos fones, do mouse e do teclado."),
            Row(Action::WidgetSystem, "Sistema", "Uso do processador e da memória."),
            Row(Action::WidgetMusic, "Música", "O que está tocando."),
            Row(Action::WidgetPhoto, "Foto", "Uma foto da sua pasta; troca a cada 15 minutos."),
            Row(Action::WidgetPhotoFolder, "Pasta das fotos", "De onde vêm as fotos do widget de foto."),
            Row(Action::GlassWidgets, "Cartão de vidro nos widgets", "Desligado: só o texto sobre o papel de parede."),
        ],
    },
    // ---------- Produtividade ----------
    Page {
        name: "Ambientes",
        sub: "Janelas no lugar certo, com o teclado e entre monitores.",
        icon: "\u{E8F1}",
        section: "Produtividade",
        top: Top::None,
        rows: &[ROW_OVERVIEW, ROW_TILE, ROW_ALT_TAB, ROW_WIN_MONITORS, ROW_DESK_MONITORS],
    },
    Page {
        name: "Automações",
        sub: "Automações sem programação: Quando → Se → Então.",
        icon: "\u{E945}",
        section: "Produtividade",
        top: Top::None,
        rows: &[
            Row(Action::Flow, "VitralNT Flow", "Desligado, nenhuma automação fica esperando avisos."),
            Row(Action::FlowNew, "Nova automação", "Escolha o Quando, o Se e até três ações."),
            Row(Action::FlowRecipes, "Restaurar as receitas prontas", "Traz de volta os exemplos da lista, desligados."),
        ],
    },
    Page {
        name: "Pesquisa",
        sub: "A busca rápida de apps, arquivos, contas e comandos.",
        icon: "\u{E721}",
        section: "Produtividade",
        top: Top::None,
        rows: &[ROW_SEARCH_KEY],
    },
    Page {
        name: "Área de transferência",
        sub: "O histórico do que você copia fica só no seu PC.",
        icon: "\u{E77F}",
        section: "Produtividade",
        top: Top::None,
        rows: &[ROW_CLIP_AGE, ROW_CLIP_IGNORED, ROW_CLIP_IMAGES],
    },
    Page {
        name: "Ferramentas",
        sub: "Explorador, conversor, expansor de texto e aviso da internet.",
        icon: "\u{E90F}",
        section: "Produtividade",
        top: Top::None,
        rows: &[
            ROW_ASSISTANT,
            ROW_CONVERTER,
            ROW_EXPLORER,
            Row(Action::ExplorerOpen, "Abrir o explorador agora", "Suas pastas numa janela do VitralNT (Ctrl+Alt+E)"),
            ROW_QUICKLOOK,
            ROW_EXPANDER,
            Row(Action::TextExpanderEdit, "Editar abreviações", "Abre a lista no Bloco de Notas. Salve e ela vale na hora."),
            ROW_NET,
        ],
    },
    // ---------- Integrações ----------
    Page {
        name: "Inteligência artificial",
        sub: "Agentes, projetos e cotas de IA.",
        icon: "\u{E943}",
        section: "Integrações",
        top: Top::None,
        rows: &[
            Row(Action::AgentBoard, "Sessões de agentes", "Vê quem está trabalhando, aguardando ou concluiu."),
            Row(Action::KeepAwake, "Manter o PC acordado", "Evita a suspensão automática enquanto há agentes trabalhando."),
            Row(Action::AiUsage, "Uso das IAs", "Mantém o painel de limites acessível pela barra superior."),
        ],
    },
    Page {
        name: "Celular",
        sub: "Controle remoto e arquivos pelo Wi-Fi, sem instalar nada.",
        icon: "\u{E8EA}",
        section: "Integrações",
        top: Top::None,
        rows: &[
            ROW_PHONE,
            ROW_PHONE_PAIR,
            Row(Action::PhoneKey, "Trocar a chave", "Desconecta os celulares pareados antes."),
        ],
    },
    Page {
        name: "Aplicativos",
        sub: "Navegador rápido, jogos, música e avisos dos apps.",
        icon: "\u{E71D}",
        section: "Integrações",
        top: Top::None,
        rows: &[
            ROW_BROWSER,
            ROW_GAME,
            Row(Action::Google, "App do Google no centro", "Fixa o app do Google no meio da tela, acima do dock; o X volta à tela inicial. Sem ele, abre a página de download."),
            ROW_LYRICS,
            ROW_NOTIFICATIONS,
        ],
    },
    // ---------- Sistema ----------
    Page {
        name: "Monitores",
        sub: "Um dock em cada tela e o que acontece quando um monitor sai e volta.",
        icon: "\u{E7F8}",
        section: "Sistema",
        top: Top::None,
        rows: &[ROW_DOCK_ALL, ROW_DESK_MONITORS, ROW_WIN_MONITORS, ROW_MINI],
    },
    Page {
        name: "Atalhos",
        sub: "Ações que você usa sem tirar as mãos do teclado.",
        icon: "\u{E765}",
        section: "Sistema",
        top: Top::None,
        rows: &[ROW_SEARCH_KEY, ROW_ASSISTANT, ROW_ALT_TAB, ROW_OVERVIEW, ROW_TILE, ROW_GAME, ROW_BROWSER, ROW_CONVERTER, ROW_QUICKLOOK],
    },
    Page {
        name: "Desempenho",
        sub: "Menos memória e menos placa de vídeo quando você precisar.",
        icon: "\u{EC4A}",
        section: "Sistema",
        top: Top::None,
        rows: &[ROW_QUALITY, ROW_GLASS_ENGINE, ROW_GLASS_DOCK, ROW_GLASS_BAR, ROW_GLASS_ISLAND, ROW_GLASS_PANELS, ROW_MOTION, ROW_BATTERY, ROW_RESTART],
    },
    Page {
        name: "Privacidade",
        sub: "O que sai do PC, o que fica guardado e o que aparece nos prints.",
        icon: "\u{E72E}",
        section: "Sistema",
        top: Top::None,
        rows: &[ROW_PRINT, ROW_CLIP_IMAGES, ROW_CLIP_AGE, ROW_CLIP_IGNORED, ROW_LYRICS, ROW_EXPANDER, ROW_PHONE, ROW_NET, ROW_UPDATE],
    },
    Page {
        name: "Diagnóstico",
        sub: "Saúde do VitralNT, cópias das configurações e consertos.",
        icon: "\u{E9D9}",
        section: "Sistema",
        top: Top::None,
        rows: &[
            ROW_USAGE,
            Row(Action::Welcome, "Rever as boas-vindas", "Mostra de novo os 3 passos do primeiro uso: tema, idioma e lugar do dock."),
            ROW_RESTART,
            Row(Action::Export, "Exportar tudo", "Configurações, dock, temas, regras, notas e tarefas num arquivo só, para trocar de PC ou formatar."),
            Row(Action::Import, "Importar uma cópia", "Traz tudo de volta. O que você tem agora fica guardado antes."),
            Row(Action::RestoreSettings, "Configurações anteriores", "Volta para a cópia automática de um dia anterior (o VitralNT guarda 7)."),
            ROW_UPDATE,
        ],
    },
];

/// Quanto cada opção custa quando ligada: 0 = nada que valha etiqueta, 1 = leve (quase nada),
/// 2 = médio (alguns MB ou um pouco de placa de vídeo), 3 = alto (dezenas de MB ou uso contínuo).
/// As medições estão no BENCHMARKS.md; aqui só a ordem de grandeza.
fn impact(a: Action) -> u8 {
    use Action::*;
    match a {
        Wallpaper | WallpaperVideo | Browser => 3,
        Dock | Bar | Quality | GlassDock | GlassBar | GlassIsland | GlassPanels | Google | DockAll => 2,
        Magnify | Mini | Stats | Tray | IslandActivities | Lyrics | Notifications | AltTab | GameOverlay | AgentBoard | AiUsage | Phone | Widgets
        | GlassWidgets | Flow | Genie | DockFall | ClipImages | DeskRules | DeskVirtual | TextExpander | NetMonitor => 1,
        _ => 0,
    }
}

const IMPACT_LABEL: [&str; 4] = ["", "Consumo leve", "Consumo médio", "Consumo alto"];

fn impact_color(c: &Ctx, level: u8, a: f32) {
    match level {
        1 => c.color(0.36, 0.82, 0.52, a),
        2 => c.color(0.98, 0.76, 0.30, a),
        _ => c.color(1.0, 0.52, 0.38, a),
    }
}

impl Action {
    fn id(self) -> usize {
        self as usize
    }

    pub fn from_id(id: usize) -> Option<Self> {
        PAGES.iter().flat_map(|p| p.rows).map(|r| r.0).find(|a| a.id() == id)
    }
}

pub struct Snapshot {
    pub values: Vec<(Action, String)>,
    /// Regras do Flow (lista) e, quando uma está aberta, os campos do editor.
    pub flow: Vec<FlowRow>,
    pub flow_editor: Option<Vec<FlowRow>>,
    pub scale: f32,
    pub contrast: bool,
    pub reduced: bool,
    pub notch: bool,
    /// Quantas mudanças dá para desfazer.
    pub undo: usize,
}

impl Snapshot {
    fn text(&self, action: Action) -> &str {
        self.values.iter().find(|(a, _)| *a == action).map_or("", |(_, value)| value)
    }

    fn on(&self, action: Action) -> bool {
        self.text(action) == "Ligado"
    }
}

/// Resultados da busca: (página, linha), sem repetir a mesma opção. Cada palavra da busca
/// precisa aparecer no título, na explicação ou no nome da página (em português ou no idioma
/// atual, sem diferença de acentos e maiúsculas).
#[cfg(test)]
fn search_rows(query: &str) -> Vec<(usize, &'static Row)> {
    search_rows_with(query, &|_| String::new())
}

/// Palavras do dia a dia que levam ao nome usado nas configurações (já sem acentos).
const SYNONYMS: &[(&str, &[&str])] = &[
    ("esconder", &["ocultar", "sumir", "escondida"]),
    ("ocultar", &["sumir", "escondida"]),
    ("desligar", &["energia"]),
    ("atualizacao", &["versao"]),
    ("atualizar", &["versao"]),
    ("genio", &["minimizar", "entram"]),
    ("minimizar", &["entram", "minimiza"]),
    ("expose", &["visao", "janelas"]),
    ("zoom", &["ampliar"]),
    ("exemplo", &["conheca"]),
    ("wifi", &["rede", "internet", "conexao"]),
    ("internet", &["rede", "wifi", "conexao"]),
    ("som", &["volume", "audio", "fone"]),
    ("audio", &["som", "volume"]),
    ("fone", &["audio", "som"]),
    ("bateria", &["energia", "economia"]),
    ("cor", &["tema", "destaque", "cores"]),
    ("cores", &["tema", "destaque"]),
    ("escuro", &["tema", "preto"]),
    ("claro", &["tema"]),
    ("transparencia", &["vidro", "transparente"]),
    ("transparente", &["vidro"]),
    ("blur", &["vidro", "desfoque"]),
    ("desfoque", &["vidro"]),
    ("teclado", &["atalho", "tecla"]),
    ("tecla", &["atalho"]),
    ("hotkey", &["atalho"]),
    ("pasta", &["explorador", "arquivos"]),
    ("explorer", &["explorador"]),
    ("telefone", &["celular"]),
    ("phone", &["celular"]),
    ("musica", &["midia", "player", "letra"]),
    ("player", &["midia", "musica"]),
    ("inicializar", &["iniciar", "windows"]),
    ("memoria", &["desempenho", "ram"]),
    ("ram", &["desempenho", "memoria"]),
    ("lento", &["desempenho", "economia"]),
    ("travando", &["desempenho", "diagnostico"]),
    ("notificacao", &["aviso", "notificacoes"]),
    ("notificacoes", &["avisos", "aviso"]),
    ("ia", &["inteligencia", "assistente", "agentes"]),
    ("chatgpt", &["inteligencia", "assistente"]),
    ("gemini", &["inteligencia", "assistente"]),
    ("claude", &["inteligencia", "assistente", "agentes"]),
    ("relogio", &["hora", "data"]),
    ("hora", &["relogio"]),
    ("wallpaper", &["parede"]),
    ("live", &["parede", "animado"]),
    ("fundo", &["parede"]),
    ("print", &["captura", "prints"]),
    ("captura", &["print"]),
    ("lingua", &["idioma"]),
    ("tela", &["monitor", "monitores"]),
    ("taskbar", &["barra"]),
    ("notch", &["ilha"]),
    ("animacao", &["movimento", "animacoes"]),
    ("animacoes", &["movimento"]),
    ("clipboard", &["transferencia"]),
    ("copiados", &["transferencia"]),
];

/// Distância de edição até 1 (uma letra trocada, sobrando ou faltando)?
fn one_typo(a: &str, b: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if edits > 1 {
            return false;
        }
        match a.len().cmp(&b.len()) {
            std::cmp::Ordering::Greater => i += 1,
            std::cmp::Ordering::Less => j += 1,
            std::cmp::Ordering::Equal => {
                // Duas letras vizinhas trocadas ("vidor" → "vidro") contam como um erro só.
                if i + 1 < a.len() && a[i] == b[j + 1] && a[i + 1] == b[j] {
                    i += 1;
                    j += 1;
                }
                i += 1;
                j += 1;
            }
        }
    }
    edits + (a.len() - i) + (b.len() - j) <= 1
}

/// Pontos de uma palavra da busca num texto (0 = não achou): inteira > sinônimo > com um erro de digitação.
fn word_score(w: &str, hay: &str) -> f32 {
    if hay.contains(w) {
        return 1.0;
    }
    if SYNONYMS.iter().any(|(k, alts)| *k == w && alts.iter().any(|a| hay.contains(a))) {
        return 0.6;
    }
    // Um erro de digitação, em palavras de 4 letras ou mais (também no começo de uma palavra maior).
    if w.chars().count() >= 4
        && hay.split(|c: char| !c.is_alphanumeric()).any(|t| {
            let n = w.chars().count();
            one_typo(w, t) || (t.chars().count() > n && one_typo(w, &t.chars().take(n).collect::<String>()))
        })
    {
        return 0.4;
    }
    0.0
}

/// Busca com o valor atual de cada opção ("Ctrl+Shift+Espaço", "Ligado"...) e em ordem de
/// relevância: o título vale mais que o nome da página, que vale mais que a explicação.
fn search_rows_with(query: &str, value: &dyn Fn(Action) -> String) -> Vec<(usize, &'static Row)> {
    let words: Vec<String> = crate::command::plain(query).split_whitespace().map(str::to_string).collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut seen: Vec<Action> = Vec::new();
    let mut out: Vec<(f32, usize, &'static Row)> = Vec::new();
    for (i, page) in PAGES.iter().enumerate() {
        for row in page.rows {
            if seen.contains(&row.0) {
                continue;
            }
            let title = crate::command::plain(&format!("{} {}", row.1, tr(row.1)));
            let name = crate::command::plain(&format!("{} {}", page.name, tr(page.name)));
            let rest = crate::command::plain(&format!("{} {} {}", row.2, tr(row.2), value(row.0)));
            let mut total = 0.0;
            for w in &words {
                let best = (word_score(w, &title) * 4.0).max(word_score(w, &name) * 3.0).max(word_score(w, &rest) * 2.0);
                if best <= 0.0 {
                    total = -1.0;
                    break;
                }
                total += best;
            }
            if total > 0.0 {
                seen.push(row.0);
                out.push((total, i, row));
            }
        }
    }
    out.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    out.into_iter().map(|(_, i, r)| (i, r)).collect()
}

/// Itens da lista lateral: (página, ou None para o título de uma seção; seção; y desde o topo
/// da lista; altura), em DIP.
fn nav_layout() -> Vec<(Option<usize>, &'static str, f32, f32)> {
    let mut v = Vec::new();
    let mut y = 0.0;
    let mut section = "";
    for (i, page) in PAGES.iter().enumerate() {
        if page.section != section {
            section = page.section;
            v.push((None, section, y, HEAD_H));
            y += HEAD_H;
        }
        v.push((Some(i), section, y, TAB_H));
        y += TAB_H + 1.0;
    }
    v
}

fn nav_height() -> f32 {
    nav_layout().last().map_or(0.0, |(_, _, y, h)| y + h)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Tab(usize),
    Row(usize),
    /// A chave de liga/desliga de uma regra do Flow.
    Switch(usize),
    /// A caixa de texto do editor do Flow.
    Text,
    /// A caixa de busca.
    Search,
    Undo,
    Close,
}

struct Prefs {
    win: GlassWin,
    owner: HWND,
    dwrite: IDWriteFactory,
    h1: IDWriteTextFormat,
    brand: IDWriteTextFormat,
    page: usize,
    /// Opção escolhida pelo teclado (na página atual).
    row: usize,
    /// O teclado está na lista de páginas (e não nas opções).
    in_tabs: bool,
    /// Mostra o contorno de foco (só depois de usar o teclado).
    keys: bool,
    hover: Option<Hit>,
    press: Option<Hit>,
    mouse: Option<(f32, f32)>,
    hits: Vec<(Hit, D2D_RECT_F)>,
    /// Rolagem na tela e para onde ela está indo (desliza até lá).
    scroll: f32,
    scroll_to: f32,
    /// Quando a página atual entrou (as opções chegam uma atrás da outra) e de que lado.
    page_at: Instant,
    page_dir: f32,
    /// Topo do realce da lista de páginas (desliza até a página atual).
    nav_glow: Option<f32>,
    /// Posição de cada chave (0 desligada, 1 ligada), por página e linha.
    knobs: std::collections::HashMap<(usize, usize), f32>,
    drawn: Instant,
    /// Rolagem da lista de páginas (quando não cabe na janela).
    nav_scroll: f32,
    snapshot: Snapshot,
    preview_started: Option<Instant>,
    preview_from: f32,
    dirty: bool,
    tracking: bool,
    /// Texto do aviso personalizado (editor do Flow) e se está sendo digitado.
    edit: crate::textedit::TextEdit,
    editing: bool,
    /// Busca nas configurações e se ela está recebendo o teclado.
    search: crate::textedit::TextEdit,
    searching: bool,
}

thread_local! {
    static OPEN: RefCell<Option<Prefs>> = const { RefCell::new(None) };
}

fn fonts(dwrite: &IDWriteFactory, s: f32) -> windows_core::Result<(IDWriteTextFormat, IDWriteTextFormat)> {
    let ui = w!("Segoe UI");
    Ok((
        text::format(dwrite, ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 26.0 * s, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        text::format(dwrite, ui, DWRITE_FONT_WEIGHT_SEMI_BOLD, 21.0 * s, DWRITE_TEXT_ALIGNMENT_LEADING)?,
    ))
}

/// Largura do texto em pixels.
fn measure(dwrite: &IDWriteFactory, fmt: &IDWriteTextFormat, t: &str) -> f32 {
    let wide: Vec<u16> = t.encode_utf16().collect();
    unsafe {
        dwrite
            .CreateTextLayout(&wide, fmt, 10_000.0, 100.0)
            .and_then(|l| {
                let mut m = DWRITE_TEXT_METRICS::default();
                l.GetMetrics(&mut m).map(|_| m.widthIncludingTrailingWhitespace)
            })
            .unwrap_or(t.chars().count() as f32 * 7.0)
    }
}

/// Abre (ou traz para a frente) as Configurações no monitor do mouse.
pub fn open(gpu: &Gpu, owner: HWND, prints: bool, snapshot: Snapshot) -> windows_core::Result<()> {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
        return Ok(());
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let area = crate::sys::monitor_info(hmon).rcWork;
    let s = crate::sys::monitor_scale(hmon);
    let w = ((W * s) as i32).min(area.right - area.left - 24);
    let h = ((H * s) as i32).min(area.bottom - area.top - 24);
    let left = (area.left + area.right - w) / 2;
    let top = (area.top + area.bottom - h) / 2;
    let mut params = panel_params(RADIUS);
    params.tint = [0.035, 0.04, 0.055, 0.86];
    params.cursor_radius = 140.0;
    params.cursor_intensity = 0.07;
    let mut win = GlassWin::new(gpu, RECT { left, top, right: left + w, bottom: top + h }, s, true, prints, params)?;
    win.set_topmost(false);
    let (h1, brand) = fonts(&gpu.dwrite, s)?;
    win.show_animated(true, 0.5, 0.5);
    unsafe {
        let _ = SetForegroundWindow(win.hwnd);
        let _ = SetFocus(Some(win.hwnd));
    }
    let p = Prefs {
        win,
        owner,
        dwrite: gpu.dwrite.clone(),
        h1,
        brand,
        page: 0,
        row: 0,
        in_tabs: true,
        keys: false,
        hover: None,
        press: None,
        mouse: None,
        hits: Vec::new(),
        scroll: 0.0,
        scroll_to: 0.0,
        page_at: Instant::now(),
        page_dir: 1.0,
        nav_glow: None,
        knobs: Default::default(),
        drawn: Instant::now(),
        nav_scroll: 0.0,
        snapshot,
        preview_started: None,
        preview_from: 1.0,
        dirty: true,
        tracking: false,
        edit: crate::textedit::TextEdit::new("Texto do aviso", false),
        editing: false,
        search: crate::textedit::TextEdit::new("Buscar nas configurações", false),
        searching: false,
    };
    OPEN.with(|o| *o.borrow_mut() = Some(p));
    Ok(())
}

/// Fecha (a janela some e a memória dela volta).
pub fn close() {
    // Tira primeiro: destruir a janela manda mensagens para ela mesma.
    let p = OPEN.with(|o| o.try_borrow_mut().ok().and_then(|mut g| g.take()));
    if let Some(p) = p {
        crate::fadeout::push(p.win, 0.5, 0.5);
    }
}

pub fn is_open() -> bool {
    OPEN.with(|o| o.try_borrow().map(|g| g.is_some()).unwrap_or(true))
}

pub fn hwnd() -> Option<HWND> {
    OPEN.with(|o| o.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.win.hwnd)))
}

/// Retângulo na tela (a captura do fundo usa).
pub fn screen_rect() -> Option<RECT> {
    OPEN.with(|o| o.try_borrow().ok().and_then(|g| g.as_ref().map(|p| p.win.rect)))
}

pub fn dirty() -> bool {
    OPEN.with(|o| o.try_borrow().ok().is_some_and(|g| g.as_ref().is_some_and(|p| p.dirty)))
}

pub fn invalidate() {
    with(|p| p.dirty = true);
}

/// O fundo atrás da janela mudou.
pub fn mark_bg_dirty() {
    with(|p| {
        p.win.bg_dirty = true;
        p.dirty = true;
    });
}

/// O idioma mudou: só redesenhar (os textos são traduzidos ao desenhar).
pub fn relabel() {
    invalidate();
}

fn with(f: impl FnOnce(&mut Prefs)) {
    OPEN.with(|o| {
        if let Ok(mut g) = o.try_borrow_mut() {
            if let Some(p) = g.as_mut() {
                f(p);
            }
        }
    });
}

/// Demonstração: abre direto numa página.
pub fn show_page(name: &str) {
    if let Some(i) = PAGES.iter().position(|p| p.name == name) {
        with(|p| p.set_page(i));
    }
}

pub fn sync(snapshot: Snapshot) {
    with(|p| {
        let before = p.preview_size();
        let old = std::mem::replace(&mut p.snapshot, snapshot);
        if old.flow_editor.is_some() != p.snapshot.flow_editor.is_some() {
            // Abriu ou fechou o editor: começa do alto, na página das automações.
            p.page = FLOW_PAGE;
            p.row = 0;
            p.enter(1.0);
            p.editing = false;
            p.search.set("");
            p.searching = false;
        }
        if !p.editing {
            let text = p.snapshot.flow_editor.as_ref().and_then(|e| e.iter().find(|r| r.text)).map(|r| r.value.clone());
            if let Some(text) = text {
                p.edit.set(&text);
            }
        }
        let new = &p.snapshot;
        if !new.reduced && (old.scale != new.scale || old.notch != new.notch || old.reduced) {
            p.preview_from = if old.reduced { before * 0.88 } else { before };
            p.preview_started = Some(Instant::now());
        } else if new.reduced {
            p.preview_started = None;
        }
        p.dirty = true;
    });
}

/// Desenha, se precisar. Erro: fecha a janela (o resto do Vitral segue).
pub fn frame(gpu: &Gpu, capture: Option<&Capture>, quality: Quality) {
    let failed = OPEN.with(|o| {
        let Ok(mut g) = o.try_borrow_mut() else { return false };
        let Some(p) = g.as_mut() else { return false };
        if !p.dirty {
            return false;
        }
        match p.frame(gpu, capture, quality) {
            Ok(()) => false,
            Err(e) => {
                log::warn!("configurações: erro ao desenhar ({e})");
                true
            }
        }
    });
    if failed {
        close();
    }
}

/// Mensagens da janela. `None`: o Windows trata.
pub fn handle(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let mut want_close = false;
    let mut owner = None;
    let r = OPEN.with(|o| {
        let Ok(mut g) = o.try_borrow_mut() else { return None };
        let p = g.as_mut()?;
        owner = Some(p.owner);
        let (r, close) = p.handle(msg, wp, lp);
        want_close = close;
        r
    });
    if want_close {
        close();
        if let Some(owner) = owner {
            unsafe {
                let _ = PostMessageW(Some(owner), WM_APP_PREFERENCE, WPARAM(CLOSED), LPARAM(0));
            }
        }
        return Some(LRESULT(0));
    }
    r
}

fn inside(r: &D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Valor de liga/desliga (vira uma chave em vez de texto).
fn toggle_of(v: &str) -> Option<bool> {
    match v {
        "Ligado" => Some(true),
        "Desligado" => Some(false),
        _ => None,
    }
}

impl Prefs {
    fn s(&self) -> f32 {
        self.win.scale
    }

    fn query(&self) -> &str {
        self.search.text.trim()
    }

    /// Mostrando resultados da busca (em vez de uma página)?
    fn results(&self) -> bool {
        !self.query().is_empty()
    }

    fn rows(&self) -> Vec<RowView> {
        if self.results() {
            return search_rows_with(self.query(), &|a| self.snapshot.text(a).to_string())
                .into_iter()
                .map(|(page, r)| RowView {
                    post: r.0.id(),
                    title: r.1.to_string(),
                    hint: format!("{} · {}", tr(PAGES[page].name), tr(r.2)),
                    value: self.snapshot.text(r.0).to_string(),
                    switch: None,
                    text: false,
                    impact: impact(r.0),
                })
                .collect();
        }
        let editor = self.snapshot.flow_editor.as_ref().filter(|_| self.page == FLOW_PAGE);
        if let Some(ed) = editor {
            return ed
                .iter()
                .enumerate()
                .map(|(j, r)| RowView { post: FLOW_FIELD + j, title: r.title.clone(), hint: r.hint.clone(), value: r.value.clone(), switch: None, text: r.text, impact: 0 })
                .collect();
        }
        let mut v: Vec<RowView> = PAGES[self.page]
            .rows
            .iter()
            .map(|r| RowView { post: r.0.id(), title: r.1.to_string(), hint: r.2.to_string(), value: self.snapshot.text(r.0).to_string(), switch: None, text: false, impact: impact(r.0) })
            .collect();
        if self.page == FLOW_PAGE {
            v.extend(self.snapshot.flow.iter().enumerate().map(|(i, r)| RowView {
                post: FLOW_RULE + i,
                title: r.title.clone(),
                hint: r.hint.clone(),
                value: r.value.clone(),
                switch: Some(FLOW_SWITCH + i),
                text: false,
                impact: 0,
            }));
        }
        v
    }

    fn post(&self, id: usize, lp: isize) {
        unsafe {
            let _ = PostMessageW(Some(self.owner), WM_APP_PREFERENCE, WPARAM(id), LPARAM(lp));
        }
    }

    /// Termina de digitar o aviso: manda o texto ao app.
    fn commit_text(&mut self) {
        if !self.editing {
            return;
        }
        self.editing = false;
        let b = Box::into_raw(Box::new(self.edit.text.clone()));
        unsafe {
            if PostMessageW(Some(self.owner), WM_APP_PREFERENCE, WPARAM(FLOW_TEXT), LPARAM(b as isize)).is_err() {
                drop(Box::from_raw(b));
            }
        }
        self.dirty = true;
    }

    /// O que vai no alto da página atual (nada nos resultados e no editor do Flow).
    fn top(&self) -> Top {
        if self.results() || (self.page == FLOW_PAGE && self.snapshot.flow_editor.is_some()) {
            Top::None
        } else {
            PAGES[self.page].top
        }
    }

    /// Altura (DIP) do cartão do alto, com o espaço até as opções.
    fn top_h(&self) -> f32 {
        match self.top() {
            Top::None => 0.0,
            Top::Overview => OVERVIEW_H + ROW_GAP + 4.0,
            _ => PREVIEW_H + ROW_GAP + 4.0,
        }
    }

    fn content_h(&self) -> f32 {
        let n = self.rows().len() as f32;
        self.top_h() + (n * (ROW_H + ROW_GAP) - ROW_GAP).max(0.0)
    }

    fn view_h(&self) -> f32 {
        let (_, hp) = self.win.size_px();
        hp / self.s() - ROWS_TOP - 18.0
    }

    fn max_scroll(&self) -> f32 {
        (self.content_h() - self.view_h()).max(0.0)
    }

    fn set_scroll(&mut self, v: f32) {
        let v = v.clamp(0.0, self.max_scroll());
        if (v - self.scroll_to).abs() > 0.1 {
            self.scroll_to = v;
            self.dirty = true;
        }
    }

    /// Conteúdo novo na direita: volta ao alto e anima a entrada.
    fn enter(&mut self, dir: f32) {
        self.scroll = 0.0;
        self.scroll_to = 0.0;
        self.page_at = Instant::now();
        self.page_dir = dir;
        self.knobs.clear();
        self.dirty = true;
    }

    fn nav_view_h(&self) -> f32 {
        let (_, hp) = self.win.size_px();
        hp / self.s() - NAV_TOP - NAV_BOTTOM
    }

    fn set_nav_scroll(&mut self, v: f32) {
        let v = v.clamp(0.0, (nav_height() - self.nav_view_h()).max(0.0));
        if (v - self.nav_scroll).abs() > 0.1 {
            self.nav_scroll = v;
            self.dirty = true;
        }
    }

    /// Rola a lista de páginas até a página atual ficar à mostra.
    fn ensure_nav_visible(&mut self) {
        let Some((_, _, y, h)) = nav_layout().into_iter().find(|(p, ..)| *p == Some(self.page)) else { return };
        // Na primeira página de uma seção, mostra também o título dela.
        let first = self.page == 0 || PAGES[self.page - 1].section != PAGES[self.page].section;
        let top = if first { (y - HEAD_H).max(0.0) } else { y };
        let view = self.nav_view_h();
        if top < self.nav_scroll {
            self.set_nav_scroll(top);
        } else if y + h > self.nav_scroll + view {
            self.set_nav_scroll(y + h - view);
        }
    }

    /// Rola até a opção escolhida ficar à mostra (na primeira, mostra também o cartão do alto).
    fn ensure_visible(&mut self) {
        if self.row == 0 {
            self.set_scroll(0.0);
            return;
        }
        let top = self.top_h() + self.row as f32 * (ROW_H + ROW_GAP);
        let bottom = top + ROW_H;
        let view = self.view_h();
        if top < self.scroll_to {
            self.set_scroll(top);
        } else if bottom > self.scroll_to + view {
            self.set_scroll(bottom - view);
        }
    }

    fn set_page(&mut self, page: usize) {
        if page != self.page || self.results() {
            self.enter(if page < self.page { -1.0 } else { 1.0 });
            self.page = page;
            self.row = 0;
            self.hover = None;
            self.search.set("");
            self.searching = false;
        }
        self.ensure_nav_visible();
        self.dirty = true;
    }

    /// A busca mudou: volta para o primeiro resultado.
    fn search_changed(&mut self) {
        self.row = 0;
        // Sem animar a cada letra digitada.
        self.scroll = 0.0;
        self.scroll_to = 0.0;
        self.knobs.clear();
        self.hover = None;
        self.dirty = true;
    }

    fn activate(&mut self, row: usize) {
        if let Some(r) = self.rows().get(row) {
            self.row = row;
            if r.text {
                self.editing = true;
            } else {
                self.post(r.post, 0);
            }
            self.dirty = true;
        }
    }

    fn preview_size(&self) -> f32 {
        let target = self.snapshot.scale;
        if crate::appearance::reduced_motion() {
            return target;
        }
        self.preview_started.map_or(target, |start| {
            let t = (start.elapsed().as_secs_f32() / 0.18).clamp(0.0, 1.0);
            self.preview_from + (target - self.preview_from) * (1.0 - (1.0 - t).powi(3))
        })
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.iter().rev().find(|(_, r)| inside(r, x, y)).map(|(h, _)| *h)
    }

    fn undo(&mut self) {
        if self.snapshot.undo > 0 {
            self.post(UNDO, 0);
        }
    }

    fn handle(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> (Option<LRESULT>, bool) {
        let pt = || ((lp.0 & 0xffff) as i16 as f32, ((lp.0 >> 16) & 0xffff) as i16 as f32);
        match msg {
            WM_MOUSEACTIVATE => (Some(LRESULT(MA_ACTIVATE as isize)), false),
            WM_NCHITTEST => {
                // Arrastar pelo alto da janela (fora dos botões).
                let mut p = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                unsafe {
                    let _ = ScreenToClient(self.win.hwnd, &mut p);
                }
                let (x, y) = (p.x as f32, p.y as f32);
                if y < 70.0 * self.s() && self.hit(x, y).is_none() {
                    return (Some(LRESULT(HTCAPTION as isize)), false);
                }
                (Some(LRESULT(HTCLIENT as isize)), false)
            }
            WM_MOVE => {
                let mut r = RECT::default();
                unsafe {
                    let _ = GetWindowRect(self.win.hwnd, &mut r);
                }
                if r != self.win.rect {
                    self.win.rect = r;
                    self.win.bg_dirty = true;
                    self.dirty = true;
                }
                (Some(LRESULT(0)), false)
            }
            WM_ACTIVATE => {
                self.dirty = true;
                (None, false)
            }
            WM_MOUSEMOVE => {
                let (x, y) = pt();
                if !self.tracking {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.win.hwnd, dwHoverTime: 0 };
                    unsafe {
                        let _ = TrackMouseEvent(&mut t);
                    }
                    self.tracking = true;
                }
                let h = self.hit(x, y);
                if h != self.hover {
                    self.hover = h;
                    self.dirty = true;
                }
                // O brilho do vidro segue o mouse.
                if self.mouse.is_none_or(|(mx, my)| (mx - x).abs() + (my - y).abs() > 6.0) {
                    self.mouse = Some((x, y));
                    self.dirty = true;
                }
                (Some(LRESULT(0)), false)
            }
            WM_MOUSE_LEAVE => {
                self.tracking = false;
                self.hover = None;
                self.mouse = None;
                self.press = None;
                self.dirty = true;
                (Some(LRESULT(0)), false)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = pt();
                self.press = self.hit(x, y);
                if self.press != Some(Hit::Text) {
                    self.commit_text();
                }
                if self.press != Some(Hit::Search) {
                    self.searching = false;
                }
                self.keys = false;
                self.dirty = true;
                (Some(LRESULT(0)), false)
            }
            WM_LBUTTONUP => {
                let (x, y) = pt();
                let h = self.hit(x, y);
                let pressed = self.press.take();
                self.dirty = true;
                if h.is_none() || h != pressed {
                    return (Some(LRESULT(0)), false);
                }
                match h {
                    Some(Hit::Close) => return (Some(LRESULT(0)), true),
                    Some(Hit::Undo) => self.undo(),
                    Some(Hit::Search) => {
                        self.searching = true;
                        self.in_tabs = false;
                    }
                    Some(Hit::Tab(i)) => {
                        self.in_tabs = true;
                        self.set_page(i);
                    }
                    Some(Hit::Row(i)) => {
                        self.in_tabs = false;
                        self.activate(i);
                    }
                    Some(Hit::Switch(i)) => {
                        self.in_tabs = false;
                        self.row = i;
                        if let Some(id) = self.rows().get(i).and_then(|r| r.switch) {
                            self.post(id, 0);
                        }
                    }
                    Some(Hit::Text) => {
                        self.in_tabs = false;
                        self.editing = true;
                    }
                    None => {}
                }
                (Some(LRESULT(0)), false)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
                // A rodinha rola a lista de páginas quando o mouse está sobre ela.
                let mut p = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                unsafe {
                    let _ = ScreenToClient(self.win.hwnd, &mut p);
                }
                if (p.x as f32) < SIDE * self.s() {
                    let v = self.nav_scroll - delta * 48.0;
                    self.set_nav_scroll(v);
                } else {
                    let v = self.scroll_to - delta * 84.0;
                    self.set_scroll(v);
                }
                (Some(LRESULT(0)), false)
            }
            WM_KEYDOWN if self.editing => {
                self.dirty = true;
                match wp.0 {
                    0x0D | 0x1B => self.commit_text(),
                    vk => {
                        let _ = self.edit.key(vk as u16, self.win.hwnd);
                    }
                }
                (Some(LRESULT(0)), false)
            }
            WM_CHAR if self.editing => {
                if let Some(ch) = char::from_u32(wp.0 as u32) {
                    if self.edit.char(ch) {
                        self.dirty = true;
                    }
                }
                (Some(LRESULT(0)), false)
            }
            WM_KEYDOWN if self.searching => {
                self.dirty = true;
                self.keys = true;
                match wp.0 {
                    0x1B => {
                        // Esc: primeiro limpa, depois sai da busca.
                        if self.search.text.is_empty() {
                            self.searching = false;
                        } else {
                            self.search.set("");
                            self.search_changed();
                        }
                    }
                    0x0D => {
                        let row = self.row;
                        self.activate(row);
                    }
                    0x26 | 0x28 => {
                        let n = self.rows().len();
                        if n > 0 {
                            self.row = if wp.0 == 0x26 { (self.row + n - 1) % n } else { (self.row + 1) % n };
                            self.ensure_visible();
                        }
                    }
                    0x09 => {
                        self.searching = false;
                        self.in_tabs = false;
                    }
                    vk => {
                        if self.search.key(vk as u16, self.win.hwnd) == crate::textedit::KeyResult::Changed {
                            self.search_changed();
                        }
                    }
                }
                (Some(LRESULT(0)), false)
            }
            WM_CHAR if self.searching => {
                if let Some(ch) = char::from_u32(wp.0 as u32) {
                    if self.search.char(ch) {
                        self.search_changed();
                    }
                }
                (Some(LRESULT(0)), false)
            }
            // Começar a digitar em qualquer lugar abre a busca (o espaço continua mudando a opção).
            WM_CHAR => {
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                match char::from_u32(wp.0 as u32) {
                    Some(ch) if !ctrl && !ch.is_control() && ch != ' ' => {
                        self.searching = true;
                        self.in_tabs = false;
                        if self.search.char(ch) {
                            self.search_changed();
                        }
                        (Some(LRESULT(0)), false)
                    }
                    _ => (None, false),
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let n_pages = PAGES.len();
                let prev = (self.page + n_pages - 1) % n_pages;
                let next = (self.page + 1) % n_pages;
                self.keys = true;
                self.dirty = true;
                match wp.0 {
                    0x1B if self.results() => {
                        self.search.set("");
                        self.search_changed();
                    }
                    0x1B => return (Some(LRESULT(0)), true),
                    0x46 if ctrl => {
                        self.searching = true;
                        self.in_tabs = false;
                    }
                    0x5A if ctrl => self.undo(),
                    0x09 if ctrl => self.set_page(if shift { prev } else { next }),
                    0x09 => self.in_tabs = !self.in_tabs,
                    0x21 => self.set_page(prev),
                    0x22 => self.set_page(next),
                    0x26 | 0x28 => {
                        let up = wp.0 == 0x26;
                        if self.in_tabs {
                            self.set_page(if up { prev } else { next });
                        } else {
                            let n = self.rows().len();
                            if n > 0 {
                                self.row = if up { (self.row + n - 1) % n } else { (self.row + 1) % n };
                                self.ensure_visible();
                            }
                        }
                    }
                    0x25 => self.in_tabs = true,
                    0x27 => self.in_tabs = false,
                    0x0D | 0x20 => {
                        if self.in_tabs {
                            self.in_tabs = false;
                        } else {
                            let row = self.row;
                            self.activate(row);
                        }
                    }
                    _ => return (None, false),
                }
                (Some(LRESULT(0)), false)
            }
            WM_SETCURSOR => {
                let cursor = match self.hover {
                    Some(Hit::Search | Hit::Text) => IDC_IBEAM,
                    Some(_) => IDC_HAND,
                    None => IDC_ARROW,
                };
                unsafe {
                    if let Ok(c) = LoadCursorW(None, cursor) {
                        SetCursor(Some(c));
                    }
                }
                (Some(LRESULT(1)), false)
            }
            WM_CLOSE => (Some(LRESULT(0)), true),
            _ => (None, false),
        }
    }

    fn frame(&mut self, gpu: &Gpu, capture: Option<&Capture>, quality: Quality) -> windows_core::Result<()> {
        let s = self.s();
        let (wp, hp) = self.win.size_px();
        let shape = ShapeRect { x: 0.0, y: 0.0, w: wp, h: hp };
        let animating = self.preview_started.is_some_and(|t| t.elapsed().as_millis() < 200);
        if !animating {
            self.preview_started = None;
        }
        let still = crate::appearance::reduced_motion();
        let dt = self.drawn.elapsed().as_secs_f32().clamp(0.004, 0.05);
        self.drawn = Instant::now();
        let mut moving = false;
        // Tudo o que o desenho lê, separado da janela (que o vidro precisa mutável).
        let max = self.max_scroll();
        // A lista pode ter encolhido (opção que some): nunca passa do fim.
        self.scroll_to = self.scroll_to.clamp(0.0, max);
        let gap = self.scroll_to - self.scroll;
        if still || gap.abs() < 0.3 {
            self.scroll = self.scroll_to;
        } else {
            self.scroll += gap * (1.0 - (-dt * 18.0).exp());
            moving = true;
        }
        let glow_to = nav_layout().into_iter().find(|(p, ..)| *p == Some(self.page)).map_or(0.0, |n| n.2);
        let glow = match self.nav_glow {
            Some(y) if !still && (glow_to - y).abs() > 0.3 => {
                moving = true;
                y + (glow_to - y) * (1.0 - (-dt * 22.0).exp())
            }
            _ => glow_to,
        };
        self.nav_glow = Some(glow);
        let t_page = if still { 60.0 } else { self.page_at.elapsed().as_secs_f32() };
        let page_dir = self.page_dir;
        moving |= t_page < 0.6;
        // Quanto a linha `i` já entrou (0 a 1), com freada no fim.
        let arrive = |i: usize| {
            let t = ((t_page - i.min(9) as f32 * 0.024) / 0.24).clamp(0.0, 1.0);
            1.0 - (1.0 - t).powi(3)
        };
        let view_h = self.view_h();
        let content_h = self.content_h();
        let psize = self.preview_size();
        let top = self.top();
        let top_h = self.top_h();
        let results = self.results();
        let query = self.query().to_string();
        let (page_i, hover, press, keys, in_tabs, row_i, scroll, nav_scroll) = (self.page, self.hover, self.press, self.keys, self.in_tabs, self.row, self.scroll, self.nav_scroll);
        let nav_view_h = self.nav_view_h();
        let active = unsafe { GetForegroundWindow() } == self.win.hwnd;
        let cursor = self.mouse;
        let snapshot = &self.snapshot;
        let rows = self.rows();
        let editing = self.editing;
        let searching = self.searching;
        let knob_page = if results { usize::MAX } else { self.page };
        let knobs = &mut self.knobs;
        let moving_ref = &mut moving;
        let edit = &mut self.edit;
        let search = &mut self.search;
        let (h1, brand, dwrite) = (&self.h1, &self.brand, &self.dwrite);
        let mut hits: Vec<(Hit, D2D_RECT_F)> = Vec::new();
        // Chaves das regras: por cima das linhas (o clique na chave não abre o editor).
        let mut switches: Vec<(Hit, D2D_RECT_F)> = Vec::new();
        let draw = |c: &Ctx| {
            let whole = c;
            let d2d = c.d2d;
            let stroke = |r: D2D_RECT_F, radius: f32, width: f32| unsafe {
                d2d.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, c.brush, width, None);
            };
            let (ar, ag, ab) = crate::appearance::accent();
            let light = crate::appearance::light();
            // Destaque mais claro para texto sobre o vidro escuro (mais escuro no modo claro).
            let accent_text = |c: &Ctx, a: f32| {
                if light {
                    c.color(ar * 0.7, ag * 0.7, ab * 0.7, a);
                } else {
                    c.color(ar + (1.0 - ar) * 0.4, ag + (1.0 - ag) * 0.4, ab + (1.0 - ab) * 0.4, a);
                }
            };
            // Brilho fino na borda (luz batendo no vidro).
            c.white(0.12);
            stroke(rect(0.5 * s, 0.5 * s, wp - s, hp - s), RADIUS * s, 1.0 * s);

            // --- barra lateral ---
            let side = rect(10.0 * s, 10.0 * s, (SIDE - 10.0) * s, hp - 20.0 * s);
            c.white(0.045);
            c.fill_round(side, (RADIUS - 8.0) * s);
            c.white(0.07);
            stroke(side, (RADIUS - 8.0) * s, 1.0 * s);
            // Marca: engrenagem num círculo de destaque + nome.
            let badge = rect(24.0 * s, 24.0 * s, 34.0 * s, 34.0 * s);
            c.accent(0.9);
            c.fill_round(badge, 17.0 * s);
            c.color(1.0, 1.0, 1.0, 0.97);
            text::draw(d2d, &c.fonts.icon_big, c.brush, "\u{E713}", badge);
            c.white(0.95);
            text::draw(d2d, brand, c.brush, "VitralNT", rect(68.0 * s, 20.0 * s, 130.0 * s, 26.0 * s));
            c.white(0.5);
            text::draw(d2d, &c.fonts.small, c.brush, "Configurações", rect(69.0 * s, 44.0 * s, 140.0 * s, 16.0 * s));
            // Busca (a caixa recebe DIP).
            let sbox = rect(20.0, SEARCH_TOP, SIDE - 30.0, SEARCH_H);
            search.draw(c, dwrite, &c.fonts.body, sbox, searching && active, hover == Some(Hit::Search));
            let sbox_px = rect(sbox.left * s, sbox.top * s, (sbox.right - sbox.left) * s, (sbox.bottom - sbox.top) * s);
            if search.text.is_empty() && !searching {
                c.white(0.45);
                text::draw(d2d, &c.fonts.small_icon, c.brush, "\u{E721}", rect(sbox_px.right - 28.0 * s, sbox_px.top, 20.0 * s, sbox_px.bottom - sbox_px.top));
            }
            hits.push((Hit::Search, sbox_px));
            // Lista de páginas, por seção (rola se não couber).
            let nav_clip = rect(12.0 * s, NAV_TOP * s - 4.0 * s, (SIDE - 14.0) * s, nav_view_h * s + 8.0 * s);
            unsafe { d2d.PushAxisAlignedClip(&nav_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
            if !results {
                // Realce da página atual: desliza de uma para a outra.
                let r = rect(20.0 * s, (NAV_TOP + glow - nav_scroll) * s, (SIDE - 30.0) * s, TAB_H * s);
                c.accent(0.20);
                c.fill_round(r, 10.0 * s);
                c.white(0.05);
                c.fill_round(r, 10.0 * s);
                c.accent(0.30);
                stroke(r, 10.0 * s, 1.0 * s);
                c.accent(1.0);
                c.fill_round(rect(r.left + 5.0 * s, r.top + 8.0 * s, 3.0 * s, TAB_H * s - 16.0 * s), 1.5 * s);
            }
            for (item, section, y, h) in nav_layout() {
                let r = rect(20.0 * s, (NAV_TOP + y - nav_scroll) * s, (SIDE - 30.0) * s, h * s);
                if r.bottom < nav_clip.top || r.top > nav_clip.bottom {
                    continue;
                }
                let Some(i) = item else {
                    c.white(0.42);
                    let label = tr(section).to_uppercase();
                    text::draw(d2d, &c.fonts.small, c.brush, &label, rect(r.left + 10.0 * s, r.top + 7.0 * s, r.right - r.left - 12.0 * s, 18.0 * s));
                    continue;
                };
                let page = &PAGES[i];
                let sel = i == page_i && !results;
                if !sel {
                    let lv = crate::hoverfx::level(&r, hover == Some(Hit::Tab(i)));
                    if lv > 0.002 {
                        c.white(if press == Some(Hit::Tab(i)) { 0.10 } else { 0.065 } * lv);
                        c.fill_round(r, 10.0 * s);
                    }
                }
                if keys && in_tabs && i == page_i && active && !searching {
                    c.accent(0.9);
                    stroke(r, 10.0 * s, 1.5 * s);
                }
                if sel {
                    accent_text(c, 1.0);
                } else {
                    c.white(0.6);
                }
                text::draw(d2d, &c.fonts.icon, c.brush, page.icon, rect(r.left + 13.0 * s, r.top, 20.0 * s, h * s));
                c.white(if sel { 0.97 } else { 0.74 });
                text::draw(d2d, if sel { &c.fonts.title } else { &c.fonts.body }, c.brush, page.name, rect(r.left + 40.0 * s, r.top, r.right - r.left - 46.0 * s, h * s));
                let clip = D2D_RECT_F { top: r.top.max(nav_clip.top), bottom: r.bottom.min(nav_clip.bottom), ..r };
                if clip.bottom > clip.top {
                    hits.push((Hit::Tab(i), clip));
                }
            }
            unsafe { d2d.PopAxisAlignedClip() };
            let nav_max = (nav_height() - nav_view_h).max(0.0);
            if nav_max > 0.5 {
                let track = nav_view_h * s - 8.0 * s;
                let th = track * (nav_view_h / nav_height()).clamp(0.1, 1.0);
                let ty = NAV_TOP * s + (track - th) * (nav_scroll / nav_max);
                c.white(0.22);
                c.fill_round(rect((SIDE - 16.0) * s, ty, 3.0 * s, th), 1.5 * s);
            }
            c.white(0.32);
            text::draw(d2d, &c.fonts.small, c.brush, concat!("VitralNT ", env!("CARGO_PKG_VERSION")), rect(24.0 * s, hp - 34.0 * s, 160.0 * s, 16.0 * s));

            // --- cabeçalho ---
            let right = wp - 22.0 * s;
            // Fechar: círculo de vidro com X (vermelho ao passar o mouse).
            let close = rect(wp - 52.0 * s, 22.0 * s, 30.0 * s, 30.0 * s);
            if hover == Some(Hit::Close) {
                c.color(0.9, 0.25, 0.25, if press == Some(Hit::Close) { 0.95 } else { 0.8 });
                c.fill_round(close, 15.0 * s);
                c.color(1.0, 1.0, 1.0, 1.0);
            } else {
                c.white(0.08);
                c.fill_round(close, 15.0 * s);
                c.white(0.75);
            }
            text::draw(d2d, &c.fonts.small_icon, c.brush, "\u{E8BB}", close);
            hits.push((Hit::Close, close));
            // Desfazer: só aparece depois de uma mudança.
            let mut header_right = close.left - 10.0 * s;
            if snapshot.undo > 0 {
                let label = tr("Desfazer").into_owned();
                let lw = measure(dwrite, &c.fonts.button, &label);
                let ur = rect(close.left - 10.0 * s - lw - 46.0 * s, 22.0 * s, lw + 46.0 * s, 30.0 * s);
                c.accent(if hover == Some(Hit::Undo) { if press == Some(Hit::Undo) { 0.4 } else { 0.3 } } else { 0.18 });
                c.fill_round(ur, 15.0 * s);
                accent_text(c, 1.0);
                text::draw(d2d, &c.fonts.small_icon, c.brush, "\u{E7A7}", rect(ur.left + 12.0 * s, ur.top, 18.0 * s, 30.0 * s));
                text::draw(d2d, &c.fonts.button, c.brush, &label, rect(ur.left + 34.0 * s, ur.top, lw + 4.0 * s, 30.0 * s));
                hits.push((Hit::Undo, ur));
                header_right = ur.left - 10.0 * s;
            }
            let (title, sub) = if results {
                let n = rows.len();
                (
                    format!("{} “{query}”", tr("Resultados para")),
                    if n == 0 { tr("Nenhuma opção encontrada. Tente outra palavra.").into_owned() } else { format!("{n} {}", tr(if n == 1 { "opção" } else { "opções" })) },
                )
            } else {
                (tr(PAGES[page_i].name).into_owned(), tr(PAGES[page_i].sub).into_owned())
            };
            {
                let k = arrive(0);
                let c = &Ctx { alpha: whole.alpha * k, ..*whole };
                let x = CX * s + (1.0 - k) * 10.0 * s;
                c.white(0.97);
                text::draw(d2d, h1, c.brush, &title, rect(x, 22.0 * s, header_right - CX * s, 36.0 * s));
                c.white(0.55);
                text::draw(d2d, &c.fonts.body, c.brush, &sub, rect(x + 1.0, 60.0 * s, right - CX * s - 50.0 * s, 20.0 * s));
            }

            // --- opções (rolam se não couberem) ---
            let view = rect(CX * s - 4.0 * s, ROWS_TOP * s - 6.0 * s, right - CX * s + 8.0 * s, hp - ROWS_TOP * s - 12.0 * s);
            unsafe { d2d.PushAxisAlignedClip(&view, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
            // Cartão do alto: resumo (Visão geral) ou prévia (páginas de aparência).
            let k0 = arrive(0);
            let card_top = (ROWS_TOP - scroll + (1.0 - k0) * 16.0 * page_dir) * s;
            let c = &Ctx { alpha: whole.alpha * k0, ..*whole };
            match top {
                Top::None => {}
                Top::Overview => {
                    let card = rect(CX * s, card_top, right - CX * s, OVERVIEW_H * s);
                    if card.bottom > view.top {
                        draw_overview(c, dwrite, card, snapshot);
                    }
                }
                kind => {
                    let card = rect(CX * s, card_top, right - CX * s, PREVIEW_H * s);
                    if card.bottom > view.top {
                        draw_preview(c, card, snapshot, psize, kind);
                    }
                }
            }
            let c = whole;
            let mut y = (ROWS_TOP + top_h) * s - scroll * s;
            let first_row = usize::from(top_h > 0.0);
            for (i, row) in rows.iter().enumerate() {
                let k = arrive(i + first_row);
                let c = &Ctx { alpha: whole.alpha * k, ..*whole };
                let r = rect(CX * s, y + (1.0 - k) * 16.0 * page_dir * s, right - CX * s, ROW_H * s);
                y += (ROW_H + ROW_GAP) * s;
                if r.bottom < view.top || r.top > view.bottom {
                    continue;
                }
                let over = hover == Some(Hit::Row(i));
                // A chave do realce não muda com a rolagem.
                let lv = crate::hoverfx::level(&rect(9000.0 + i as f32 * 4.0, 9000.0, 1.0, 1.0), over);
                c.white(if press == Some(Hit::Row(i)) { 0.14 } else { 0.058 + 0.045 * lv });
                c.fill_round(r, 16.0 * s);
                c.white(0.08 + 0.09 * lv);
                stroke(r, 16.0 * s, 1.0 * s);
                if keys && !in_tabs && row_i == i && active {
                    c.accent(0.95);
                    stroke(r, 16.0 * s, 2.0 * s);
                }
                let value = row.value.as_str();
                // Valor à direita: caixa de texto, chave (liga/desliga) ou etiqueta com seta.
                let toggle = if row.text { None } else { toggle_of(value) };
                let ctrl_w = match toggle {
                    _ if row.text => {
                        let fw = (300.0 * s).min((r.right - r.left) * 0.55);
                        let fr = rect(r.right - 16.0 * s - fw, r.top + 13.0 * s, fw, ROW_H * s - 26.0 * s);
                        // A caixa recebe DIP.
                        let fr_dip = rect(fr.left / s, fr.top / s, (fr.right - fr.left) / s, (fr.bottom - fr.top) / s);
                        edit.draw(c, dwrite, &c.fonts.body, fr_dip, editing && active, hover == Some(Hit::Text));
                        if fr.bottom > view.top && fr.top < view.bottom {
                            hits.push((Hit::Text, fr));
                        }
                        fw + 16.0 * s
                    }
                    Some(on) => {
                        let (tw, th) = (44.0 * s, 24.0 * s);
                        let t = rect(r.right - 18.0 * s - tw, (r.top + r.bottom - th) * 0.5, tw, th);
                        if row.switch.is_some() && t.bottom > view.top && t.top < view.bottom {
                            switches.push((Hit::Switch(i), rect(t.left - 8.0 * s, t.top - 8.0 * s, tw + 16.0 * s, th + 16.0 * s)));
                        }
                        // A bolinha desliza e a cor vem junto.
                        let goal = f32::from(u8::from(on));
                        let v = knobs.entry((knob_page, i)).or_insert(goal);
                        if still || (*v - goal).abs() < 0.01 {
                            *v = goal;
                        } else {
                            *v += (goal - *v) * (1.0 - (-dt * 20.0).exp());
                            *moving_ref = true;
                        }
                        let v = *v;
                        c.white(0.14 * (1.0 - v));
                        c.fill_round(t, th * 0.5);
                        c.white(0.2 * (1.0 - v));
                        stroke(t, th * 0.5, 1.0 * s);
                        c.accent(0.95 * v);
                        c.fill_round(t, th * 0.5);
                        let k = th - 6.0 * s;
                        // No meio do caminho ela estica um pouco.
                        let long = k + 5.0 * s * (1.0 - (v * 2.0 - 1.0).abs());
                        let kx = t.left + 3.0 * s + (tw - 6.0 * s - long) * v;
                        c.color(0.0, 0.0, 0.0, 0.16);
                        c.fill_round(rect(kx, t.top + 4.0 * s, long, k), k * 0.5);
                        c.color(1.0, 1.0, 1.0, 0.85 + 0.15 * v);
                        c.fill_round(rect(kx, t.top + 3.0 * s, long, k), k * 0.5);
                        tw + 18.0 * s
                    }
                    None => {
                        let label = tr(value).into_owned();
                        let lw = measure(dwrite, &c.fonts.button, &label).min(220.0 * s);
                        let ch = 26.0 * s;
                        let cw = lw + 40.0 * s;
                        let chip = rect(r.right - 16.0 * s - cw, (r.top + r.bottom - ch) * 0.5, cw, ch);
                        if !label.is_empty() {
                            c.accent(0.18 + 0.12 * lv);
                            c.fill_round(chip, ch * 0.5);
                            accent_text(c, 1.0);
                            text::draw(d2d, &c.fonts.button, c.brush, &label, rect(chip.left + 12.0 * s, chip.top, lw + 4.0 * s, ch));
                        }
                        accent_text(c, 0.9);
                        text::draw(d2d, &c.fonts.small_icon, c.brush, "\u{E76C}", rect(chip.right - 24.0 * s + 2.0 * s * lv, chip.top, 14.0 * s, ch));
                        cw + 16.0 * s
                    }
                };
                let hint_w = r.right - r.left - 36.0 * s - ctrl_w;
                let mut tw = hint_w;
                // Etiqueta de consumo no fim da linha do título.
                if row.impact > 0 {
                    let label = tr(IMPACT_LABEL[row.impact as usize]).into_owned();
                    let lw = measure(dwrite, &c.fonts.small, &label);
                    let iw = lw + 18.0 * s;
                    let ir = rect(r.left + 18.0 * s + tw - iw, r.top + 10.0 * s, iw, 19.0 * s);
                    impact_color(c, row.impact, 0.16);
                    c.fill_round(ir, 9.5 * s);
                    impact_color(c, row.impact, 0.95);
                    text::draw(d2d, &c.fonts.small, c.brush, &label, rect(ir.left + 9.0 * s, ir.top, lw + 4.0 * s, 19.0 * s));
                    tw -= iw + 8.0 * s;
                }
                c.white(0.96);
                text::draw(d2d, &c.fonts.title, c.brush, &row.title, rect(r.left + 18.0 * s, r.top + 9.0 * s, tw, 22.0 * s));
                c.white(0.56);
                text::draw(d2d, &c.fonts.small, c.brush, &row.hint, rect(r.left + 18.0 * s, r.top + 32.0 * s, hint_w, 18.0 * s));
                // Só a parte visível recebe clique.
                let clip = D2D_RECT_F { top: r.top.max(view.top), bottom: r.bottom.min(view.bottom), ..r };
                if clip.bottom > clip.top {
                    hits.push((Hit::Row(i), clip));
                }
            }
            if results && rows.is_empty() {
                c.white(0.5);
                text::draw(d2d, &c.fonts.body, c.brush, "Busque por palavras como “vidro”, “bateria”, “celular” ou “atalho”.", rect(CX * s + 4.0 * s, ROWS_TOP * s + 8.0 * s, right - CX * s, 22.0 * s));
            }
            unsafe { d2d.PopAxisAlignedClip() };
            // Barrinha de rolagem quando há mais do que cabe.
            if max > 0.5 {
                let track = view.bottom - view.top - 16.0 * s;
                let th = track * (view_h / content_h).clamp(0.1, 1.0);
                let ty = view.top + 8.0 * s + (track - th) * (scroll / max);
                c.white(0.25);
                c.fill_round(rect(right + 4.0 * s, ty, 3.0 * s, th), 1.5 * s);
            }
        };
        let result = self.win.draw(gpu, capture, quality, shape, cursor, draw);
        hits.extend(switches);
        self.hits = hits;
        self.dirty = animating || moving;
        result
    }
}

fn card_bg(c: &Ctx, card: D2D_RECT_F) {
    let s = c.scale;
    c.white(0.05);
    c.fill_round(card, 18.0 * s);
    c.white(0.08);
    unsafe {
        c.d2d.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: card, radiusX: 18.0 * s, radiusY: 18.0 * s }, c.brush, 1.0 * s, None);
    }
}

/// Resumo da Visão geral: memória agora, o que está ligado e o que as etiquetas querem dizer.
fn draw_overview(c: &Ctx, dwrite: &IDWriteFactory, card: D2D_RECT_F, v: &Snapshot) {
    let s = c.scale;
    let d2d = c.d2d;
    card_bg(c, card);
    let x = card.left + 18.0 * s;
    let w = card.right - card.left - 36.0 * s;
    c.white(0.96);
    let usage = v.text(Action::Usage);
    let line = if usage.is_empty() { tr("O VitralNT está aberto").into_owned() } else { format!("{}: {usage}", tr("Memória do VitralNT agora")) };
    text::draw(d2d, &c.fonts.title, c.brush, &line, rect(x, card.top + 14.0 * s, w, 22.0 * s));
    let parts: [(Action, &str); 7] = [
        (Action::Dock, "Dock"),
        (Action::Bar, "Barra superior"),
        (Action::Widgets, "Widgets"),
        (Action::Phone, "Celular"),
        (Action::Flow, "Automações"),
        (Action::Notifications, "Notificações na ilha"),
        (Action::GameOverlay, "Faixa de jogos"),
    ];
    let mut on: Vec<String> = vec![tr("Ilha").into_owned()];
    on.extend(parts.iter().filter(|(a, _)| v.on(*a)).map(|(_, n)| tr(n).into_owned()));
    c.white(0.62);
    text::draw(d2d, &c.fonts.body, c.brush, &format!("{}: {}", tr("Ligados"), on.join(" · ")), rect(x, card.top + 42.0 * s, w, 20.0 * s));
    c.white(0.5);
    text::draw(d2d, &c.fonts.small, c.brush, "As etiquetas mostram quanto cada opção gasta quando está ligada:", rect(x, card.top + 70.0 * s, w, 16.0 * s));
    let legend = [(1u8, "quase nada"), (2, "alguns MB ou um pouco de placa de vídeo"), (3, "dezenas de MB ou uso contínuo")];
    // Uma por linha, com as explicações alinhadas: cabe em qualquer idioma.
    let labels = legend.map(|(level, _)| tr(IMPACT_LABEL[level as usize]).into_owned());
    let widest = labels.iter().map(|l| measure(dwrite, &c.fonts.small, l)).fold(0.0, f32::max);
    for (i, ((level, what), label)) in legend.into_iter().zip(&labels).enumerate() {
        let chip = rect(x, card.top + (94.0 + 24.0 * i as f32) * s, widest + 18.0 * s, 19.0 * s);
        impact_color(c, level, 0.16);
        c.fill_round(chip, 9.5 * s);
        impact_color(c, level, 0.95);
        text::draw(d2d, &c.fonts.small, c.brush, label, rect(chip.left + 9.0 * s, chip.top, widest + 4.0 * s, 19.0 * s));
        c.white(0.55);
        text::draw(d2d, &c.fonts.small, c.brush, what, rect(chip.right + 10.0 * s, chip.top, x + w - chip.right - 10.0 * s, 19.0 * s));
    }
}

/// Prévia: uma "tela" pequena com a barra, a ilha e o dock como estão configurados agora;
/// a parte da página atual ganha um contorno.
fn draw_preview(c: &Ctx, card: D2D_RECT_F, v: &Snapshot, size: f32, kind: Top) {
    let s = c.scale;
    let d2d = c.d2d;
    let stroke = |r: D2D_RECT_F, radius: f32| unsafe {
        d2d.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, c.brush, 1.6 * s, None);
    };
    card_bg(c, card);
    let screen = rect(card.left + 16.0 * s, card.top + 14.0 * s, card.right - card.left - 32.0 * s, card.bottom - card.top - 28.0 * s);
    c.accent(0.22);
    c.fill_round(screen, 12.0 * s);
    c.white(0.05);
    c.fill_round(rect(screen.left, screen.top + (screen.bottom - screen.top) * 0.55, screen.right - screen.left, (screen.bottom - screen.top) * 0.45), 12.0 * s);
    let glass = |r: D2D_RECT_F, radius: f32| {
        // Vidro da prévia no tom do tema (no claro, o conteúdo escuro precisa de fundo claro).
        if crate::appearance::light() {
            c.color(1.0, 1.0, 1.0, if v.contrast { 0.97 } else { 0.78 });
        } else {
            c.color(0.02, 0.02, 0.03, if v.contrast { 0.95 } else { 0.72 });
        }
        c.fill_round(r, radius);
        c.white(0.18);
        stroke(r, radius);
    };
    let mark = |r: D2D_RECT_F, radius: f32, on: bool| {
        if on {
            c.accent(0.95);
            stroke(rect(r.left - 3.0 * s, r.top - 3.0 * s, r.right - r.left + 6.0 * s, r.bottom - r.top + 6.0 * s), radius + 3.0 * s);
        }
    };
    let all = kind == Top::Glass;
    // Barra superior: duas cápsulas nas laterais da ilha.
    if v.on(Action::Bar) {
        let (bw, bh) = (96.0 * s, 16.0 * s);
        for r in [rect(screen.left + 10.0 * s, screen.top + 6.0 * s, bw, bh), rect(screen.right - 10.0 * s - bw, screen.top + 6.0 * s, bw, bh)] {
            glass(r, bh * 0.5);
            c.white(0.7);
            for k in 0..3 {
                c.fill_round(rect(r.left + (12.0 + k as f32 * 26.0) * s, r.top + 6.0 * s, 14.0 * s, 4.0 * s), 2.0 * s);
            }
            mark(r, bh * 0.5, kind == Top::Bar || all);
        }
    } else if kind == Top::Bar {
        c.white(0.6);
        text::draw(d2d, &c.fonts.small, c.brush, "A barra superior está desligada", rect(screen.left, screen.top + 40.0 * s, screen.right - screen.left, 20.0 * s));
    }
    // Ilha no tamanho e no formato escolhidos.
    let (w, h) = (150.0 * size * s, 26.0 * size * s);
    let cx = (screen.left + screen.right) * 0.5;
    let y = screen.top + if v.notch { 0.0 } else { 6.0 * s };
    let pill = rect(cx - w * 0.5, y, w, h);
    let radius = if v.notch { 10.0 * s } else { h * 0.5 };
    glass(pill, radius);
    c.white(0.9);
    text::draw(d2d, &c.fonts.small, c.brush, if kind == Top::Island { "Prévia da ilha" } else { "Ilha" }, pill);
    mark(pill, radius, kind == Top::Island || all);
    // Dock na borda escolhida, com o tamanho dos ícones.
    if v.on(Action::Dock) {
        let size_txt = crate::command::plain(v.text(Action::DockSize));
        let icon = if size_txt.contains("peq") { 10.0 } else if size_txt.contains("gran") { 15.0 } else { 12.5 } * s;
        let edge = crate::command::plain(v.text(Action::DockEdge));
        let bar = edge.contains("barra");
        let magnify = v.on(Action::Magnify);
        let n = 7;
        let gap = 4.0 * s;
        let pad = 5.0 * s;
        let len = n as f32 * icon + (n - 1) as f32 * gap + pad * 2.0;
        let thick = icon + pad * 2.0;
        let vertical = edge.contains("esquerda") || edge.contains("direita");
        let r = if vertical {
            let full = if bar { screen.bottom - screen.top - 30.0 * s } else { len };
            let top = (screen.top + screen.bottom - full) * 0.5 + 10.0 * s;
            let left = if edge.contains("esquerda") { screen.left + 6.0 * s } else { screen.right - 6.0 * s - thick };
            rect(left, top, thick, full)
        } else {
            let full = if bar { screen.right - screen.left - 12.0 * s } else { len };
            let left = (screen.left + screen.right - full) * 0.5;
            let top = if edge.contains("cima") { screen.top + 34.0 * s } else { screen.bottom - 6.0 * s - thick };
            rect(left, top, full, thick)
        };
        let dock_radius = if bar { 6.0 * s } else { thick * 0.45 };
        glass(r, dock_radius);
        let colors = [(0.36, 0.62, 1.0), (1.0, 0.55, 0.35), (0.4, 0.82, 0.5), (0.95, 0.78, 0.3), (0.75, 0.5, 1.0), (0.3, 0.8, 0.85), (1.0, 0.45, 0.6)];
        let start = if vertical { (r.top + r.bottom - (len - pad * 2.0)) * 0.5 } else { (r.left + r.right - (len - pad * 2.0)) * 0.5 };
        for (k, (cr, cg, cb)) in colors.iter().enumerate() {
            let grow = if magnify && k == 3 { 1.3 } else if magnify && (k == 2 || k == 4) { 1.12 } else { 1.0 };
            let sz = icon * grow;
            let along = start + k as f32 * (icon + gap) + (icon - sz) * 0.5;
            let ir = if vertical {
                let x = if edge.contains("esquerda") { r.left + pad } else { r.right - pad - sz };
                rect(x, along, sz, sz)
            } else {
                let y = if edge.contains("cima") { r.top + pad } else { r.bottom - pad - sz };
                rect(along, y, sz, sz)
            };
            c.color(*cr, *cg, *cb, 0.9);
            c.fill_round(ir, sz * 0.28);
        }
        mark(r, dock_radius, kind == Top::Dock || all);
    } else if kind == Top::Dock {
        c.white(0.6);
        text::draw(d2d, &c.fonts.small, c.brush, "O dock está desligado", rect(screen.left, screen.bottom - 30.0 * s, screen.right - screen.left, 20.0 * s));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_is_on_some_page() {
        for id in 0..=Action::DemoControl as usize {
            assert!(Action::from_id(id).is_some(), "a opção {id} não está em nenhuma página");
        }
    }

    #[test]
    fn flow_page_is_automations() {
        assert_eq!(PAGES[FLOW_PAGE].name, "Automações");
        assert_eq!(PAGES[FLOW_PAGE].rows[0].0, Action::Flow);
    }

    #[test]
    fn sections_follow_the_requested_order() {
        let mut sections: Vec<&str> = Vec::new();
        for p in &PAGES {
            if sections.last() != Some(&p.section) {
                sections.push(p.section);
            }
        }
        assert_eq!(sections, ["", "Aparência", "Produtividade", "Integrações", "Sistema"]);
    }

    #[test]
    fn search_ignores_accents_and_repeats() {
        let hits = search_rows("area temporaria");
        assert!(hits.iter().any(|(_, r)| r.0 == Action::DeskTemp));
        // "Vidro ao vivo no dock" está em duas páginas, mas aparece uma vez só.
        let glass = search_rows("vidro dock");
        assert_eq!(glass.iter().filter(|(_, r)| r.0 == Action::GlassDock).count(), 1);
        // O nome da página também conta.
        assert!(search_rows("privacidade").iter().any(|(_, r)| r.0 == Action::PrintVisible));
        assert!(search_rows("").is_empty());
    }

    #[test]
    fn search_understands_everyday_words_and_typos() {
        // Sinônimo: "transparencia" leva ao vidro.
        assert!(search_rows("transparencia").iter().any(|(_, r)| r.0 == Action::GlassDock));
        // Um erro de digitação ainda acha.
        assert!(search_rows("vidor dock").iter().any(|(_, r)| r.0 == Action::GlassDock));
        // O título vem antes de quem só cita a palavra na explicação.
        let hits = search_rows("dock");
        assert!(hits.first().is_some_and(|(_, r)| crate::command::plain(r.1).contains("dock")));
        assert!(super::one_typo("celualr", "celular"));
        assert!(search_rows("genio").iter().any(|(_, r)| r.0 == Action::Genie));
        assert!(search_rows("neve").iter().any(|(_, r)| r.0 == Action::DockFall));
        assert!(!super::one_typo("clr", "celular"));
        assert!(super::one_typo("celuar", "celular"));
    }
}
