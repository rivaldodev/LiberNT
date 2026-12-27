//! Vitral Command: o que dá para digitar na busca (Alt+Espaço) para fazer algo na hora.
//! Tudo local, sem IA e sem internet. Este arquivo só entende o texto; quem executa é o app.

use vitral_core::i18n::tr;

/// Uma ação que o app executa.
#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    Brightness(u8),
    /// Brilho de um monitor só (1, 2, …), em %.
    BrightnessOn(usize, u8),
    Volume(u8),
    Mute,
    Timer(u32),
    Focus(u32),
    Theme { light: bool },
    /// Converte os arquivos selecionados no Explorer (abre a roda de conversão).
    Convert,
    /// Manda a janela ativa para o monitor N (começando em 1).
    Monitor(usize),
    /// Traduz o texto selecionado na janela ativa.
    Translate,
    /// IA no texto selecionado: o número da ação (`aitext::ACTIONS`); `usize::MAX` = mostrar o menu.
    AiText(usize),
    /// Liga/desliga "sempre no topo" na janela ativa.
    OnTop,
    /// Transparência da janela ativa (100 = normal).
    Opacity(u8),
    /// Mantém o PC acordado por N minutos (0 = desliga; `u32::MAX` = até mandar parar).
    Awake(u32),
    /// Desliga (ou suspende) daqui a N minutos.
    PowerIn { minutes: u32, sleep: bool },
    CancelPower,
    Qr(String),
    /// Copia o caminho dos arquivos selecionados no Explorer.
    CopyPaths,
    /// Modo privado do histórico de cópias por N minutos (0 = desliga).
    Private(u32),
    /// Recorte da tela daqui a N segundos (0 = agora).
    Snip(u32),
    /// Lê o texto da imagem copiada (None = a mais recente).
    Ocr(Option<std::path::PathBuf>),
    /// Fixa a imagem copiada flutuando na tela (None = a mais recente).
    PinImage(Option<std::path::PathBuf>),
    /// Gravar a tela (verdadeiro = GIF, falso = vídeo MP4).
    Record(bool),
    RecordStop,
    /// Captura própria: área, janela ou tela; abre no editor de anotações.
    Shot,
    /// Editor de anotações para a imagem (ou o último print).
    Annotate(Option<std::path::PathBuf>),
    /// Manda um texto (ou link) para o celular conectado.
    PhoneSend(String),
    /// Nota flutuante nova (com o texto, se tiver).
    Sticky(String),
    /// Régua de pixels na tela.
    Ruler,
    /// Explorador de arquivos do Vitral.
    Explorer,
    /// Todas as janelas e áreas de trabalho de uma vez.
    Overview,
    /// Modo leitura: escurece em volta da janela da frente.
    Reading,
    /// Abre a lista de abreviações do expansor de texto.
    Expansions,
    /// Abre um arquivo ou pasta.
    Open(std::path::PathBuf),
    /// Liga/desliga a pasta aberta no Explorer nos favoritos.
    FavToggle,
    /// Renomeia os arquivos selecionados no Explorer (`#` vira o número).
    Rename(String),
    RenameUndo,
    /// Acha arquivos duplicados / mostra o que ocupa espaço (pasta do Explorer ou a pessoal).
    Duplicates,
    Storage,
    /// Estado da internet agora.
    NetStatus,
    /// Conta-gotas: o próximo clique na tela copia a cor.
    Eyedropper,
    /// Lupa do Windows.
    Magnifier,
    /// Tema do Vitral (chave salva em `tema`, ex.: "pronto:oled" ou "vidro").
    VitralTheme(String),
    /// Papel de parede animado: lista das cenas e do vídeo.
    WallLive,
    /// Papel de parede só no monitor N (abre a escolha da imagem).
    WallOn(usize),
    /// Papel de parede panorâmico (uma imagem por todos os monitores).
    WallSpan,
    /// Área de trabalho: organizar os ícones por tipo.
    DeskOrganize,
    /// Guardar / voltar o arranjo dos ícones (desta combinação de monitores).
    DeskSave,
    DeskRestore,
    /// Mostrar (true), esconder (false) ou alternar (None) os ícones.
    DeskIcons(Option<bool>),
    /// Mover ou mudar o tamanho dos grupos de vidro (os ícones vão junto).
    DeskEditGroups,
    /// Pasta temporária na área de trabalho que se limpa sozinha.
    DeskTemp,
    /// Liga ou desliga: arquivo novo vai para o grupo do tipo dele.
    DeskRules,
    /// Grupo virtual novo (painel de atalhos), com o título.
    VGroupNew(String),
}

/// Resultado de um comando: algo para executar ou um texto pronto para copiar.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Run { cmd: Cmd, title: String, sub: String },
    Copy { title: String, sub: String, text: String },
    /// Cola o texto na janela que estava na frente (Ctrl+Enter só copia).
    Paste { title: String, sub: String, text: String },
}

fn run(cmd: Cmd, title: String, sub: &str) -> Out {
    Out::Run { cmd, title, sub: tr(sub).into_owned() }
}

fn copy(title: String, sub: String, text: String) -> Out {
    Out::Copy { title, sub, text }
}

/// Tira acentos e passa para minúsculas (para "transparência" = "transparencia").
pub(crate) fn plain(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        })
        .collect()
}

fn number(s: &str) -> Option<u32> {
    let s = s.trim().trim_end_matches('%').trim_end_matches("min").trim_end_matches('m').trim();
    s.parse().ok()
}

/// Palavras de cada comando (português primeiro, depois os outros idiomas mais comuns).
const BRIGHT: &[&str] = &["brilho", "brightness", "brillo", "luminosite"];
const VOLUME: &[&str] = &["volume", "vol", "volumen"];
const MUTE: &[&str] = &["mudo", "silenciar", "mute"];
const TIMER: &[&str] = &["timer", "temporizador", "minuteur"];
const FOCUS: &[&str] = &["foco", "focus", "pomodoro", "enfoque"];
const THEME: &[&str] = &["tema", "theme", "modo"];
const CONVERT: &[&str] = &["converter", "convert", "convertir"];
const MONITOR: &[&str] = &["monitor", "tela", "screen", "ecran", "pantalla"];
const TRANSLATE: &[&str] = &["traduzir", "translate", "traducir", "traduire", "tradurre"];
const AI_SUMMARY: &[&str] = &["resumir", "resuma", "resumo", "summarize", "summary", "resumen", "resumer", "riassumi"];
const AI_FIX: &[&str] = &["corrigir", "corrija", "revisar", "fix", "proofread", "corregir", "corriger", "correggi"];
const AI_FORMAL: &[&str] = &["formal", "formalizar"];
const AI_SHORTER: &[&str] = &["encurtar", "shorten", "acortar", "raccourcir", "accorcia"];
const AI_REPLY: &[&str] = &["responder", "responda", "reply", "repondre", "rispondi"];
const AI_EXPLAIN: &[&str] = &["explicar", "explique", "explain", "expliquer", "spiega"];
const AI_MENU: &[&str] = &["ia", "ai", "ki"];
const ONTOP: &[&str] = &["topo", "fixar", "ontop", "top", "sempre"];
const OPACITY: &[&str] = &["transparencia", "opacidade", "opacity", "transparency", "transparente"];
const AWAKE: &[&str] = &["acordado", "awake", "cafe", "coffee", "despierto"];
const SHUTDOWN: &[&str] = &["desligar", "shutdown", "apagar"];
const SLEEP: &[&str] = &["suspender", "dormir", "sleep"];
const QR: &[&str] = &["qr", "qrcode"];
const CLOCK: &[&str] = &["hora", "horas", "time", "relogio", "clock", "fuso"];
const COLOR: &[&str] = &["cor", "color", "colour", "couleur"];

fn is(word: &str, list: &[&str]) -> bool {
    list.contains(&word)
}

/// Entende o texto da busca. `clip`: o último texto copiado. Vazio quando não é um comando.
pub fn parse(raw: &str, clip: Option<&str>) -> Vec<Out> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let low = plain(raw);
    let mut words = low.split_whitespace();
    let first = words.next().unwrap_or("");
    let rest: Vec<&str> = words.collect();
    let rest_text = rest.join(" ");
    // O resto como foi digitado (para QR e textos), sem a primeira palavra.
    let raw_rest = raw.split_once(char::is_whitespace).map(|(_, r)| r.trim()).unwrap_or("");
    let n = rest.first().and_then(|w| number(w));
    let mut out = Vec::new();

    if let Some(c) = color(raw) {
        out.extend(c);
    }
    if is(first, COLOR) {
        if let Some(c) = color(raw_rest) {
            out.extend(c);
        }
    }
    if let Some(r) = ratio(&low) {
        out.extend(r);
    }

    if is(first, BRIGHT) {
        // "brilho 2 70" ou "brilho monitor 2 70": só aquele monitor.
        let nums: Vec<u32> = rest.iter().filter_map(|w| number(w)).collect();
        if let [m, p] = nums[..] {
            if (1..=8).contains(&m) && p <= 100 {
                out.push(run(Cmd::BrightnessOn(m as usize, p as u8), format!("{} {p}% · {} {m}", tr("Brilho"), tr("Monitor")), "Só este monitor"));
            }
        } else if let Some(p) = n.filter(|p| *p <= 100) {
            out.push(run(Cmd::Brightness(p as u8), format!("{} {p}%", tr("Brilho")), "Tela do notebook e monitores compatíveis"));
        }
    } else if is(first, VOLUME) {
        match n {
            Some(p) if p <= 100 => out.push(run(Cmd::Volume(p as u8), format!("{} {p}%", tr("Volume")), "Saída de som atual")),
            None if rest.is_empty() => {}
            _ => {}
        }
    } else if is(first, MUTE) && rest.is_empty() {
        out.push(run(Cmd::Mute, tr("Silenciar o som").into_owned(), "Aperte de novo para voltar o som"));
    } else if is(first, TIMER) {
        if let Some(m) = n.filter(|m| (1..=24 * 60).contains(m)) {
            out.push(run(Cmd::Timer(m), format!("{} {m} min", tr("Temporizador")), "Aparece na ilha"));
        }
    } else if is(first, FOCUS) {
        let m = n.unwrap_or(25);
        if (1..=240).contains(&m) {
            out.push(run(Cmd::Focus(m), format!("{} {m} min", tr("Sessão de foco")), "Pomodoro com esse tempo de foco"));
        }
    } else if is(first, THEME) && !low.starts_with("modo leitura") && !low.starts_with("modo lectura") {
        let dark = ["escuro", "dark", "oscuro", "sombre", "scuro"];
        let light = ["claro", "light", "clair", "chiaro"];
        if rest.iter().any(|w| dark.contains(w)) {
            out.push(run(Cmd::Theme { light: false }, tr("Tema escuro").into_owned(), "Windows e apps"));
        } else if rest.iter().any(|w| light.contains(w)) {
            out.push(run(Cmd::Theme { light: true }, tr("Tema claro").into_owned(), "Windows e apps"));
        } else if rest.is_empty() {
            out.push(run(Cmd::Theme { light: false }, tr("Tema escuro").into_owned(), "Windows e apps"));
            out.push(run(Cmd::Theme { light: true }, tr("Tema claro").into_owned(), "Windows e apps"));
        }
        // Temas do Vitral pelo nome ("tema midnight", "tema oled", "tema vidro").
        let want = rest_text.to_lowercase();
        if !want.is_empty() {
            let simple = |s: &str| s.to_lowercase().replace('í', "i").replace('á', "a").replace('ó', "o").replace('é', "e");
            for p in crate::appearance::PRESETS {
                if simple(p.1).contains(&simple(&want)) || p.0.contains(&want) {
                    out.push(run(Cmd::VitralTheme(format!("pronto:{}", p.0)), format!("{} {}", tr("Tema do VitralNT:"), p.1), "Dock, barra, ilha e painéis"));
                }
            }
            for b in crate::appearance::Theme::ALL {
                if simple(&tr(b.label())).contains(&simple(&want)) || b.key().contains(&want) {
                    out.push(run(Cmd::VitralTheme(b.key().to_string()), format!("{} {}", tr("Tema do VitralNT:"), tr(b.label())), "Dock, barra, ilha e painéis"));
                }
            }
        }
    } else if is(first, CONVERT) {
        out.push(run(Cmd::Convert, tr("Converter os arquivos selecionados").into_owned(), "Selecione no Explorer antes de abrir a busca"));
    } else if is(first, MONITOR) {
        if let Some(k) = n.filter(|k| (1..=9).contains(k)) {
            out.push(run(Cmd::Monitor(k as usize), format!("{} {k}", tr("Mandar a janela para o monitor")), "A janela que estava ativa"));
        }
    } else if is(first, TRANSLATE) {
        out.push(run(Cmd::Translate, tr("Traduzir o texto selecionado").into_owned(), "Abre a tradução no navegador"));
    } else if let Some(k) = [AI_SUMMARY, AI_FIX, AI_FORMAL, AI_SHORTER, AI_REPLY, AI_EXPLAIN].iter().position(|l| is(first, l)) {

        out.push(run(Cmd::AiText(k), tr(crate::aitext::ACTIONS[k].0).into_owned(), "IA no texto selecionado (Ctrl+Alt+A)"));
    } else if is(first, AI_MENU) && rest.is_empty() {
        out.push(run(Cmd::AiText(usize::MAX), tr("IA no texto selecionado").into_owned(), "Resumir, corrigir, responder… (Ctrl+Alt+A)"));
    } else if is(first, ONTOP) && (rest.is_empty() || rest_text.contains("topo") || rest_text.contains("top")) {
        out.push(run(Cmd::OnTop, tr("Sempre no topo").into_owned(), "Liga ou desliga na janela que estava ativa"));
    } else if is(first, OPACITY) {
        let p = n.unwrap_or(80).clamp(20, 100);
        out.push(run(Cmd::Opacity(p as u8), format!("{} {p}%", tr("Transparência da janela")), "100% volta ao normal"));
    } else if is(first, AWAKE) {
        let off = rest.iter().any(|w| ["off", "nao", "parar", "desligar", "stop"].contains(w));
        if off {
            out.push(run(Cmd::Awake(0), tr("Deixar o PC dormir de novo").into_owned(), "Volta ao normal"));
        } else {
            let m = n.unwrap_or(u32::MAX);
            let title = if m == u32::MAX { tr("Manter o PC acordado").into_owned() } else { format!("{} {m} min", tr("Manter o PC acordado por")) };
            out.push(run(Cmd::Awake(m), title, "A tela e o PC não apagam sozinhos"));
        }
    } else if is(first, SHUTDOWN) || is(first, SLEEP) {
        let sleep = is(first, SLEEP);
        let cancel = rest.iter().any(|w| ["cancelar", "cancel", "nao"].contains(w));
        if cancel {
            out.push(run(Cmd::CancelPower, tr("Cancelar o desligamento programado").into_owned(), "Nada vai desligar"));
        } else if let Some(m) = rest.iter().filter_map(|w| number(w)).next().filter(|m| (1..=24 * 60).contains(m)) {
            let title = if sleep { format!("{} {m} min", tr("Suspender em")) } else { format!("{} {m} min", tr("Desligar em")) };
            out.push(run(Cmd::PowerIn { minutes: m, sleep }, title, "Digite \"desligar cancelar\" para desistir"));
        }
    } else if is(first, QR) {
        if !raw_rest.is_empty() {
            let short: String = raw_rest.chars().take(60).collect();
            out.push(run(Cmd::Qr(raw_rest.to_string()), format!("{}: {short}", tr("QR Code")), "Abre o código para ler com o celular"));
        }
    } else if is(first, CLOCK) {
        out.extend(clocks(&rest_text));
    } else if OCR.contains(&low.as_str()) || is(first, &["ocr"]) {
        out.push(run(Cmd::Ocr(None), tr("Copiar o texto do último print").into_owned(), "Usa o leitor de texto do Windows, sem internet"));
    } else if PIN.contains(&low.as_str()) {
        out.push(run(Cmd::PinImage(None), tr("Fixar o último print na tela").into_owned(), "Arraste; rodinha muda o tamanho; Esc fecha"));
    } else if ["parar gravacao", "parar de gravar", "stop recording", "detener grabacion", "arreter l'enregistrement", "ferma registrazione"].iter().any(|w| low.starts_with(w)) {
        out.push(run(Cmd::RecordStop, tr("Parar a gravação").into_owned(), "O arquivo vai para Vídeos › VitralNT"));
    } else if ["gravar gif", "gif", "record gif", "grabar gif", "enregistrer gif", "registra gif"].iter().any(|w| low == *w || low.starts_with(&format!("{w} "))) {
        out.push(run(Cmd::Record(true), tr("Gravar a tela em GIF").into_owned(), "Até 60 s; o arquivo vai para Vídeos › VitralNT"));
        out.push(run(Cmd::Record(false), tr("Gravar a tela em vídeo (MP4)").into_owned(), "Arraste para escolher a área"));
    } else if ["gravar tela", "gravar a tela", "gravar video", "gravacao de tela", "gravar", "record screen", "screen recording", "grabar pantalla", "enregistrer l'ecran", "registra schermo"].iter().any(|w| low == *w || low.starts_with(&format!("{w} "))) {
        out.push(run(Cmd::Record(false), tr("Gravar a tela em vídeo (MP4)").into_owned(), "Arraste para escolher a área"));
        out.push(run(Cmd::Record(true), tr("Gravar a tela em GIF").into_owned(), "Até 60 s; o arquivo vai para Vídeos › VitralNT"));
    } else if ["anotar", "anotar print", "marcar print", "editar print", "annotate", "anotar captura", "anotar imagem", "annoter", "annota"].iter().any(|w| low == *w) {
        out.push(run(Cmd::Annotate(None), tr("Anotar o último print").into_owned(), "Setas, caixas, marca-texto, desfoque, tarja e números"));
    } else if is(first, SNIP) && rest.iter().all(|w| w.chars().all(|c| c.is_ascii_digit()) || ["s", "seg", "segundos", "sec"].contains(w)) {
        let s = n.unwrap_or(0).min(60);
        let title = if s == 0 { tr("Recortar a tela agora").into_owned() } else { format!("{} {s} s", tr("Recortar a tela daqui a")) };
        out.push(run(Cmd::Snip(s), title, "Região, janela ou tela inteira; depois fica no histórico da busca"));
        if s == 0 {
            out.push(run(Cmd::Shot, tr("Capturar e anotar").into_owned(), "Área, janela (um clique) ou tela inteira (T); abre com setas, desfoque e tarja"));
            out.push(run(Cmd::Snip(3), format!("{} 3 s", tr("Recortar a tela daqui a")), "Dá tempo de abrir um menu"));
        }
    } else if ["conta-gotas", "conta gotas", "contagotas", "pipeta", "eyedropper", "color picker", "pegar cor", "cor da tela", "cuentagotas", "pipette", "contagocce"].iter().any(|w| low.starts_with(w)) {
        out.push(run(Cmd::Eyedropper, tr("Conta-gotas").into_owned(), "Clique em qualquer lugar da tela para copiar a cor (botão direito cancela)"));
    } else if ["lupa", "magnifier", "ampliar tela", "loupe", "lente", "zoom na tela"].iter().any(|w| low.starts_with(w)) {
        out.push(run(Cmd::Magnifier, tr("Lupa").into_owned(), "A Lupa do Windows (Windows + Esc fecha)"));
    } else if let Some(c) = files(&low, first, raw_rest) {
        out.extend(c);
    } else if let Some(c) = wall(&low) {
        out.extend(c);
    } else if let Some(c) = desk(&low) {
        out.extend(c);
    } else if is(first, PATHS) && rest.is_empty() {
        out.push(run(Cmd::CopyPaths, tr("Copiar o caminho dos arquivos selecionados").into_owned(), "Selecione no Explorer antes de abrir a busca"));
    } else if is(first, PRIVATE) {
        if rest.iter().any(|w| ["off", "sair", "desligar", "stop"].contains(w)) {
            out.push(run(Cmd::Private(0), tr("Sair do modo privado").into_owned(), "O histórico de cópias volta a guardar"));
        } else {
            let m = n.unwrap_or(60).clamp(1, 24 * 60);
            out.push(run(Cmd::Private(m), format!("{} {m} min", tr("Modo privado por")), "Nada do que você copiar vai para o histórico"));
        }
    }
    if let Some(c) = clip.filter(|c| !c.trim().is_empty()) {
        out.extend(clip_tools(&low, first, c));
    }
    out
}

const SNIP: &[&str] = &["print", "captura", "capturar", "recorte", "screenshot", "snip", "captura de tela"];
const OCR: &[&str] = &["ocr", "ler texto", "texto do print", "texto da imagem", "extrair texto"];
const PIN: &[&str] = &["fixar print", "fixar imagem", "fixar captura", "pin", "flutuar"];

/// Pastas favoritas, recentes, renomear, duplicados, espaço e internet.
fn files(low: &str, first: &str, raw_rest: &str) -> Option<Vec<Out>> {
    let starts = |ws: &[&str]| ws.iter().any(|w| low == *w || low.starts_with(&format!("{w} ")));
    let mut v = Vec::new();
    if starts(&["editar grupos", "mover grupos", "redimensionar grupos", "edit groups", "move groups", "editar grupo", "modifier les groupes", "modifica gruppi"]) {
        v.push(run(Cmd::DeskEditGroups, tr("Mover ou mudar o tamanho dos grupos").into_owned(), "Os ícones de dentro vão junto; Esc termina"));
    } else if starts(&["area temporaria", "pasta temporaria", "temporario", "temp folder", "temporary area", "carpeta temporal", "dossier temporaire", "cartella temporanea"]) {
        v.push(run(Cmd::DeskTemp, tr("Abrir a área temporária").into_owned(), "Pasta na área de trabalho; o que ficar lá mais de 7 dias vai para a Lixeira"));
    } else if starts(&["regras de arquivos", "regras area de trabalho", "regras", "arquivos novos nos grupos", "desktop rules", "file rules"]) {
        v.push(run(Cmd::DeskRules, tr("Arquivos novos vão para o grupo do tipo deles").into_owned(), "Liga ou desliga (a área de trabalho precisa estar organizada em grupos)"));
    } else if starts(&["grupo virtual", "novo grupo", "virtual group", "new group", "grupo de atalhos", "groupe virtuel", "gruppo virtuale"]) {
        let words = ["grupo virtual", "novo grupo", "virtual group", "new group", "grupo de atalhos", "groupe virtuel", "gruppo virtuale"];
        let title = words.iter().find(|w| low.starts_with(*w)).map(|w| raw_rest_after(raw_rest, w)).unwrap_or_default();
        let shown = if title.is_empty() { tr("Grupo").into_owned() } else { title.clone() };
        v.push(run(Cmd::VGroupNew(title), format!("{}: {shown}", tr("Criar grupo virtual")), "Painel de atalhos na área de trabalho: arraste arquivos, pastas ou programas para dentro"));
    } else if starts(&["favoritar", "favorite", "favorito", "favoritar pasta"]) {
        v.push(run(Cmd::FavToggle, tr("Favoritar a pasta aberta no Explorer").into_owned(), "De novo tira dos favoritos"));
    } else if starts(&["fav", "favoritas", "favoritos", "pastas favoritas", "favorites", "favoris", "preferiti"]) {
        let want = low.split_once(' ').map(|(_, r)| r).unwrap_or("");
        let want = want.trim_start_matches("favoritas").trim();
        for p in crate::filetools::favorites() {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
            if want.is_empty() || plain(&name).contains(want) {
                v.push(run(Cmd::Open(p.clone()), name, &p.display().to_string()));
            }
        }
        if v.is_empty() {
            v.push(run(Cmd::FavToggle, tr("Favoritar a pasta aberta no Explorer").into_owned(), "Nenhuma pasta favorita ainda"));
        }
    } else if starts(&["recentes", "arquivos recentes", "historico de arquivos", "recent", "recent files", "recientes", "recents", "recenti"]) {
        for p in crate::filetools::recent(12) {
            let name = p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            v.push(run(Cmd::Open(p), name, "Aberto recentemente"));
        }
    } else if is(first, &["renomear", "rename", "renombrar", "renommer", "rinomina"]) && !raw_rest.is_empty() {
        if ["desfazer", "undo", "deshacer", "annuler", "annulla"].contains(&plain(raw_rest).as_str()) {
            v.push(run(Cmd::RenameUndo, tr("Desfazer o último renomear").into_owned(), "Os arquivos voltam aos nomes de antes"));
        } else {
            v.push(run(Cmd::Rename(raw_rest.to_string()), format!("{} \"{raw_rest}\"", tr("Renomear os selecionados para")), "# vira 1, 2, 3… (sem #, o número vai no fim); a extensão fica"));
        }
    } else if starts(&["desfazer renomear", "undo rename"]) {
        v.push(run(Cmd::RenameUndo, tr("Desfazer o último renomear").into_owned(), "Os arquivos voltam aos nomes de antes"));
    } else if starts(&["duplicados", "arquivos duplicados", "duplicates", "duplicate files", "duplicadas", "doublons", "duplicati"]) {
        v.push(run(Cmd::Duplicates, tr("Achar arquivos duplicados").into_owned(), "Na pasta aberta no Explorer (ou na sua pasta pessoal)"));
    } else if starts(&["espaco", "armazenamento", "o que ocupa espaco", "storage", "disk space", "espacio", "espace disque", "spazio"]) {
        v.push(run(Cmd::Storage, tr("Ver o que ocupa espaço").into_owned(), "Na pasta aberta no Explorer (ou na sua pasta pessoal)"));
    } else if starts(&["enviar ao celular", "mandar pro celular", "mandar para o celular", "celular", "send to phone", "enviar al movil", "envoyer au telephone", "invia al telefono", "на телефон", "スマホに送る", "发送到手机"]) && !raw_rest.is_empty() {
        let text = ["enviar ao celular", "mandar pro celular", "mandar para o celular", "send to phone", "enviar al movil", "envoyer au telephone", "invia al telefono", "на телефон", "スマホに送る", "发送到手机", "celular"]
            .iter()
            .find(|w| low.starts_with(*w))
            .map(|w| raw_rest_after(raw_rest, w))
            .unwrap_or_default();
        if !text.is_empty() {
            v.push(run(Cmd::PhoneSend(text.clone()), format!("{}: {}", tr("Mandar ao celular"), text.chars().take(40).collect::<String>()), "Aparece na aba Texto da página do celular"));
        } else {
            return None;
        }
    } else if starts(&["nota flutuante", "post-it", "postit", "lembrete na tela", "sticky", "sticky note", "nota adhesiva", "note adhesive", "nota adesiva"]) {
        let text = ["nota flutuante", "post-it", "postit", "lembrete na tela", "sticky note", "sticky", "nota adhesiva", "note adhesive", "nota adesiva"]
            .iter()
            .find(|w| low.starts_with(*w))
            .map(|w| raw_rest_after(raw_rest, w))
            .unwrap_or_default();
        v.push(run(Cmd::Sticky(text), tr("Nova nota flutuante").into_owned(), "Fica por cima das janelas e salva sozinha"));
    } else if starts(&["regua", "regua de pixels", "ruler", "pixel ruler", "regla", "regle", "righello"]) {
        v.push(run(Cmd::Ruler, tr("Régua de pixels").into_owned(), "Arraste; R gira; setas movem 1 px; Esc fecha"));
    } else if starts(&["explorador", "explorer", "arquivos", "files", "file explorer", "archivos", "fichiers", "explorateur", "esplora file"]) {
        v.push(run(Cmd::Explorer, tr("Explorador de arquivos").into_owned(), "Suas pastas numa janela do VitralNT (Ctrl+Alt+E)"));
    } else if starts(&["visao das janelas", "janelas", "todas as janelas", "overview", "all windows", "ventanas", "fenetres", "finestre", "окна", "ウィンドウ", "窗口"]) {
        v.push(run(Cmd::Overview, tr("Visão das janelas").into_owned(), "Ctrl+Alt+J mostra todas as janelas e áreas de trabalho de uma vez."));
    } else if starts(&["modo leitura", "leitura", "reading mode", "modo lectura", "mode lecture", "modalita lettura"]) {
        v.push(run(Cmd::Reading, tr("Modo leitura").into_owned(), "Escurece em volta da janela da frente (de novo desliga)"));
    } else if starts(&["expansoes", "abreviacoes", "expansor", "text expander", "abreviaturas", "abreviations"]) {
        v.push(run(Cmd::Expansions, tr("Editar abreviações").into_owned(), "Liga o expansor em Configurações › Geral"));
    } else if starts(&["internet", "conexao", "monitor de internet", "connection", "conexion", "connexion", "connessione"]) {
        v.push(run(Cmd::NetStatus, tr("Como está a internet").into_owned(), "Sem gastar dados: pergunta ao Windows"));
    } else {
        return None;
    }
    Some(v)
}

/// O texto original depois das palavras do comando ("nota flutuante comprar pão" → "comprar pão").
fn raw_rest_after(raw_rest: &str, words: &str) -> String {
    let skip = words.split_whitespace().count().saturating_sub(1);
    raw_rest.split_whitespace().skip(skip).collect::<Vec<_>>().join(" ")
}

/// "papel de parede panoramico", "papel de parede monitor 2".
fn wall(low: &str) -> Option<Vec<Out>> {
    if !["papel de parede", "wallpaper", "fondo de pantalla", "fond d'ecran", "sfondo"].iter().any(|w| low.contains(w)) {
        return None;
    }
    let mut v = Vec::new();
    let live = ["anima", "vivo", "live", "video", "cena", "moving"].iter().any(|w| low.contains(w));
    if live {
        v.push(run(Cmd::WallLive, tr("Papel de parede animado").into_owned(), "Cenas ao vivo ou um vídeo seu, atrás dos ícones"));
        return Some(v);
    }
    let span = ["panoram", "span", "todos", "all", "tous", "tutti"].iter().any(|w| low.contains(w));
    if span {
        v.push(run(Cmd::WallSpan, tr("Papel de parede panorâmico").into_owned(), "Uma imagem atravessando todos os monitores"));
    }
    let nums: Vec<u32> = low.split_whitespace().filter_map(number).collect();
    match nums.first() {
        Some(&m) if (1..=8).contains(&m) => v.push(run(Cmd::WallOn(m as usize), format!("{} · {} {m}", tr("Papel de parede"), tr("Monitor")), "Escolha a imagem só para este monitor")),
        _ if !span => {
            v.push(run(Cmd::WallLive, tr("Papel de parede animado").into_owned(), "Cenas ao vivo ou um vídeo seu, atrás dos ícones"));
            v.push(run(Cmd::WallSpan, tr("Papel de parede panorâmico").into_owned(), "Uma imagem atravessando todos os monitores"));
            for m in 1..=crate::sys::monitors().len().clamp(1, 4) {
                v.push(run(Cmd::WallOn(m), format!("{} · {} {m}", tr("Papel de parede"), tr("Monitor")), "Escolha a imagem só para este monitor"));
            }
        }
        _ => {}
    }
    Some(v)
}

/// Comandos da área de trabalho ("organizar area de trabalho", "esconder icones"...).
fn desk(low: &str) -> Option<Vec<Out>> {
    let desk_word = ["area de trabalho", "desktop", "escritorio", "bureau", "icones", "icons", "iconos", "icones da area"].iter().any(|w| low.contains(w));
    if !desk_word {
        return None;
    }
    let has = |ws: &[&str]| ws.iter().any(|w| low.contains(w));
    let mut v = Vec::new();
    if has(&["organizar", "organize", "arrumar", "ordenar", "organiser", "tidy"]) {
        v.push(run(Cmd::DeskOrganize, tr("Organizar os ícones por tipo").into_owned(), "Pastas, atalhos, documentos, imagens... cada um no seu grupo"));
    }
    if has(&["guardar", "salvar", "save", "sauver"]) {
        v.push(run(Cmd::DeskSave, tr("Guardar o arranjo dos ícones").into_owned(), "Para estes monitores; volta sozinho quando eles se reconectarem"));
    }
    if has(&["voltar", "restaurar", "restore", "restaurer"]) {
        v.push(run(Cmd::DeskRestore, tr("Voltar o arranjo guardado dos ícones").into_owned(), "Põe cada ícone onde estava"));
    }
    if has(&["esconder", "ocultar", "hide", "cacher"]) {
        v.push(run(Cmd::DeskIcons(Some(false)), tr("Esconder os ícones da área de trabalho").into_owned(), "Os arquivos continuam lá"));
    }
    if has(&["mostrar", "show", "afficher", "exibir"]) {
        v.push(run(Cmd::DeskIcons(Some(true)), tr("Mostrar os ícones da área de trabalho").into_owned(), ""));
    }
    if v.is_empty() {
        v.push(run(Cmd::DeskOrganize, tr("Organizar os ícones por tipo").into_owned(), "Pastas, atalhos, documentos, imagens... cada um no seu grupo"));
        v.push(run(Cmd::DeskIcons(None), tr("Esconder ou mostrar os ícones").into_owned(), "Os arquivos continuam lá"));
        v.push(run(Cmd::DeskSave, tr("Guardar o arranjo dos ícones").into_owned(), "Para estes monitores; volta sozinho quando eles se reconectarem"));
        v.push(run(Cmd::DeskRestore, tr("Voltar o arranjo guardado dos ícones").into_owned(), "Põe cada ícone onde estava"));
    }
    Some(v)
}

const PATHS: &[&str] = &["caminho", "caminhos", "path", "paths", "ruta", "chemin"];
const PRIVATE: &[&str] = &["privado", "private", "privada", "prive"];

fn short(t: &str) -> String {
    let one: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 70 { one.chars().take(68).collect::<String>() + "…" } else { one }
}

/// Transformações do último texto copiado e o que dá para tirar dele (links, cores, e-mails).
fn clip_tools(low: &str, first: &str, clip: &str) -> Vec<Out> {
    let mut out = Vec::new();
    let paste = |label: &str, text: String| Out::Paste { title: short(&text), sub: format!("{} · {}", tr(label), tr("Enter cola · Ctrl+Enter só copia")), text };
    let has = |words: &[&str]| words.iter().any(|w| low == *w || low.starts_with(&format!("{w} ")) || (low.len() >= 4 && w.starts_with(low)));
    if has(&["maiusculas", "maiuscula", "upper", "uppercase", "mayusculas", "majuscules"]) {
        out.push(paste("Em maiúsculas", clip.to_uppercase()));
    }
    if has(&["minusculas", "minuscula", "lower", "lowercase", "minuscules"]) {
        out.push(paste("Em minúsculas", clip.to_lowercase()));
    }
    if has(&["titulo", "title", "capitalizar", "capitalize"]) {
        out.push(paste("Com iniciais maiúsculas", title_case(clip)));
    }
    if has(&["uma linha", "sem quebras", "juntar linhas", "one line", "join lines"]) {
        out.push(paste("Em uma linha", clip.split_whitespace().collect::<Vec<_>>().join(" ")));
    }
    if has(&["sem espacos", "espacos", "trim", "limpar", "clean", "no spaces"]) {
        let lines: Vec<String> = clip.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
        out.push(paste("Sem espaços sobrando", lines.join("\n")));
        out.push(paste("Sem nenhum espaço", clip.chars().filter(|c| !c.is_whitespace()).collect()));
    }
    if has(&["texto puro", "colar puro", "sem formatacao", "plain", "plain text", "texto simples"]) {
        out.push(paste("Sem formatação", clip.to_string()));
    }
    if is(first, &["links", "link", "urls", "url", "enlaces", "liens"]) {
        for l in links(clip).into_iter().take(8) {
            out.push(Out::Copy { title: short(&l), sub: format!("{} · {}", tr("Link do texto copiado"), tr("Enter copia")), text: l });
        }
    }
    if is(first, &["cores", "colors", "colores", "couleurs", "cor", "color"]) {
        for c in colors_in(clip).into_iter().take(8) {
            out.push(Out::Copy { title: c.clone(), sub: format!("{} · {}", tr("Cor do texto copiado"), tr("Enter copia")), text: c });
        }
    }
    if is(first, &["emails", "email", "e-mails", "correos"]) {
        for e in emails(clip).into_iter().take(8) {
            out.push(Out::Copy { title: e.clone(), sub: format!("{} · {}", tr("E-mail do texto copiado"), tr("Enter copia")), text: e });
        }
    }
    out
}

fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut start = true;
    for c in s.chars() {
        if c.is_alphabetic() {
            if start {
                out.extend(c.to_uppercase());
            } else {
                out.extend(c.to_lowercase());
            }
            start = false;
        } else {
            out.push(c);
            start = c.is_whitespace() || c == '-' || c == '/';
        }
    }
    out
}

fn links(s: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for w in s.split(|c: char| c.is_whitespace() || c == '"' || c == '<' || c == '>' || c == '(' || c == ')') {
        let w = w.trim_end_matches(['.', ',', ';', ':', '!', '?', ']', '}']);
        let lw = w.to_lowercase();
        if (lw.starts_with("http://") || lw.starts_with("https://") || lw.starts_with("www.")) && w.len() > 8 && !v.iter().any(|x| x == w) {
            v.push(w.to_string());
        }
    }
    v
}

fn colors_in(s: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'#' {
            let hex: String = s[i + 1..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
            if hex.len() == 6 || hex.len() == 3 || hex.len() == 8 {
                let c = format!("#{}", hex.to_uppercase());
                if !v.contains(&c) {
                    v.push(c);
                }
            }
            i += 1 + hex.len();
        } else {
            i += 1;
        }
    }
    v
}

fn emails(s: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for w in s.split(|c: char| c.is_whitespace() || c == ',' || c == ';' || c == '<' || c == '>' || c == '(' || c == ')') {
        let w = w.trim_matches(['.', '"', '\'']);
        if let Some((user, host)) = w.split_once('@') {
            if !user.is_empty() && host.contains('.') && !host.starts_with('.') && !v.iter().any(|x| x == w) {
                v.push(w.to_string());
            }
        }
    }
    v
}

// ---------- cores ----------

fn hex2(s: &str) -> Option<u8> {
    u8::from_str_radix(s, 16).ok()
}

/// "#C8A96B", "c8a96b", "rgb(200, 169, 107)" → a cor em HEX, RGB e HSL.
fn color(s: &str) -> Option<Vec<Out>> {
    let t = s.trim();
    let (r, g, b) = if let Some(h) = t.strip_prefix('#').or_else(|| (t.len() == 6 && t.chars().all(|c| c.is_ascii_hexdigit()) && t.chars().any(|c| c.is_ascii_alphabetic())).then_some(t)) {
        match h.len() {
            6 => (hex2(&h[0..2])?, hex2(&h[2..4])?, hex2(&h[4..6])?),
            3 => {
                let d = |i: usize| hex2(&h[i..i + 1].repeat(2));
                (d(0)?, d(1)?, d(2)?)
            }
            _ => return None,
        }
    } else {
        let l = plain(t);
        let inner = l.strip_prefix("rgb(")?.strip_suffix(')')?;
        let v: Vec<u8> = inner.split(',').filter_map(|x| x.trim().parse().ok()).collect();
        if v.len() != 3 {
            return None;
        }
        (v[0], v[1], v[2])
    };
    let hex = format!("#{r:02X}{g:02X}{b:02X}");
    let rgb = format!("rgb({r}, {g}, {b})");
    let (h, sa, li) = hsl(r, g, b);
    let hsl = format!("hsl({h}, {sa}%, {li}%)");
    let sub = |what: &str| format!("{} · {}", tr("Cor"), tr(what));
    Some(vec![
        copy(hex.clone(), sub("Enter copia o HEX"), hex),
        copy(rgb.clone(), sub("Enter copia o RGB"), rgb),
        copy(hsl.clone(), sub("Enter copia o HSL"), hsl),
    ])
}

fn hsl(r: u8, g: u8, b: u8) -> (u32, u32, u32) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d == 0.0 {
        return (0, 0, (l * 100.0).round() as u32);
    }
    let s = d / (1.0 - (2.0 * l - 1.0).abs());
    let h = if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    (h.round() as u32 % 360, (s * 100.0).round() as u32, (l * 100.0).round() as u32)
}

// ---------- proporções ----------

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// "1920x1080" → proporção 16:9; "1920x1080 1280" → 1280 × 720 (mesma proporção).
fn ratio(low: &str) -> Option<Vec<Out>> {
    let mut parts = low.split_whitespace();
    let size = parts.next()?;
    let (w, h) = size.split_once(['x', '×', '*'])?;
    let (w, h): (u32, u32) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    if w == 0 || h == 0 || w > 100_000 || h > 100_000 {
        return None;
    }
    let g = gcd(w, h);
    let mut out = Vec::new();
    let name = format!("{}:{}", w / g, h / g);
    let dec = format!("{:.3}", w as f32 / h as f32);
    out.push(copy(format!("{w} × {h} = {name}"), format!("{} · {dec}:1 · {}", tr("Proporção"), tr("Enter copia")), name.clone()));
    let target = parts.find_map(|p| p.trim_start_matches(['p', 'h', 'w', '=']).parse::<u32>().ok());
    if let Some(t) = target.filter(|t| *t > 0) {
        // Número sozinho: nova largura. "h720": nova altura.
        let by_height = low.split_whitespace().nth(1).is_some_and(|p| p.starts_with('h'));
        let (nw, nh) = if by_height { ((t as f64 * w as f64 / h as f64).round() as u32, t) } else { (t, (t as f64 * h as f64 / w as f64).round() as u32) };
        let text = format!("{nw} × {nh}");
        out.push(copy(text.clone(), format!("{} {name} · {}", tr("Mesma proporção"), tr("Enter copia")), text));
    }
    Some(out)
}

// ---------- relógios mundiais ----------

/// Cidade → fuso do Windows (nomes das chaves do registro, iguais em todo idioma).
pub const CITIES: &[(&str, &str)] = &[
    ("São Paulo", "E. South America Standard Time"),
    ("Lisboa", "GMT Standard Time"),
    ("Londres", "GMT Standard Time"),
    ("Nova York", "Eastern Standard Time"),
    ("Los Angeles", "Pacific Standard Time"),
    ("Chicago", "Central Standard Time"),
    ("Cidade do México", "Central Standard Time (Mexico)"),
    ("Buenos Aires", "Argentina Standard Time"),
    ("Santiago", "Pacific SA Standard Time"),
    ("Bogotá", "SA Pacific Standard Time"),
    ("Paris", "Romance Standard Time"),
    ("Madri", "Romance Standard Time"),
    ("Berlim", "W. Europe Standard Time"),
    ("Roma", "W. Europe Standard Time"),
    ("Moscou", "Russian Standard Time"),
    ("Dubai", "Arabian Standard Time"),
    ("Índia", "India Standard Time"),
    ("Pequim", "China Standard Time"),
    ("Xangai", "China Standard Time"),
    ("Hong Kong", "China Standard Time"),
    ("Singapura", "Singapore Standard Time"),
    ("Tóquio", "Tokyo Standard Time"),
    ("Seul", "Korea Standard Time"),
    ("Sydney", "AUS Eastern Standard Time"),
    ("Auckland", "New Zealand Standard Time"),
    ("UTC", "UTC"),
];

/// Outros nomes das cidades (inglês e apelidos).
const ALIASES: &[(&str, &str)] = &[
    ("sp", "São Paulo"),
    ("brasil", "São Paulo"),
    ("brasilia", "São Paulo"),
    ("london", "Londres"),
    ("new york", "Nova York"),
    ("nyc", "Nova York"),
    ("ny", "Nova York"),
    ("la", "Los Angeles"),
    ("mexico", "Cidade do México"),
    ("madrid", "Madri"),
    ("berlin", "Berlim"),
    ("rome", "Roma"),
    ("moscow", "Moscou"),
    ("india", "Índia"),
    ("delhi", "Índia"),
    ("mumbai", "Índia"),
    ("beijing", "Pequim"),
    ("shanghai", "Xangai"),
    ("singapore", "Singapura"),
    ("tokyo", "Tóquio"),
    ("japao", "Tóquio"),
    ("japan", "Tóquio"),
    ("seoul", "Seul"),
    ("coreia", "Seul"),
    ("lisbon", "Lisboa"),
    ("portugal", "Lisboa"),
    ("china", "Pequim"),
    ("gmt", "UTC"),
];

/// Cidades que combinam com o texto (vazio: uma lista curta das mais usadas).
pub fn find_cities(q: &str) -> Vec<(&'static str, &'static str)> {
    let q = plain(q.trim());
    if q.is_empty() {
        return ["Nova York", "Londres", "Paris", "Tóquio", "UTC"].iter().filter_map(|c| CITIES.iter().find(|x| x.0 == *c).copied()).collect();
    }
    let mut v: Vec<(&str, &str)> = CITIES.iter().filter(|(c, _)| plain(c).starts_with(&q) || plain(c).contains(&q)).copied().collect();
    for (a, c) in ALIASES {
        if (*a == q || (q.len() >= 3 && a.starts_with(&q))) && !v.iter().any(|x| x.0 == *c) {
            if let Some(x) = CITIES.iter().find(|x| x.0 == *c) {
                v.push(*x);
            }
        }
    }
    v.truncate(6);
    v
}

fn clocks(q: &str) -> Vec<Out> {
    find_cities(q)
        .into_iter()
        .filter_map(|(city, tz)| {
            let (h, m, day) = city_time(tz)?;
            let when = match day {
                d if d > 0 => tr("amanhã").into_owned(),
                d if d < 0 => tr("ontem").into_owned(),
                _ => tr("hoje").into_owned(),
            };
            let time = format!("{h:02}:{m:02}");
            Some(copy(format!("{time} {}", tr(city)), format!("{} · {when} · {}", tr("Relógio mundial"), tr("Enter copia")), format!("{time} ({})", tr(city))))
        })
        .collect()
}

/// Hora e minuto agora no fuso, e se é ontem/hoje/amanhã em relação ao relógio local.
fn city_time(tz_key: &str) -> Option<(u16, u16, i32)> {
    use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
    use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx};
    unsafe {
        let mut i = 0;
        loop {
            let mut z = DYNAMIC_TIME_ZONE_INFORMATION::default();
            if EnumDynamicTimeZoneInformation(i, &mut z) != 0 {
                return None;
            }
            let key = String::from_utf16_lossy(&z.TimeZoneKeyName).trim_end_matches('\0').to_string();
            if key == tz_key {
                let utc = GetSystemTime();
                let mut t = Default::default();
                SystemTimeToTzSpecificLocalTimeEx(Some(&z), &utc, &mut t).ok()?;
                let local = GetLocalTime();
                let a = (t.wYear as i32, t.wMonth as i32, t.wDay as i32);
                let b = (local.wYear as i32, local.wMonth as i32, local.wDay as i32);
                let day = a.cmp(&b) as i32;
                return Some((t.wHour, t.wMinute, day));
            }
            i += 1;
            if i > 400 {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmds(s: &str) -> Vec<Cmd> {
        parse(s, None).into_iter().filter_map(|o| if let Out::Run { cmd, .. } = o { Some(cmd) } else { None }).collect()
    }

    fn copies(s: &str) -> Vec<String> {
        parse(s, None).into_iter().filter_map(|o| if let Out::Copy { text, .. } = o { Some(text) } else { None }).collect()
    }

    #[test]
    fn commands_from_the_list() {
        assert_eq!(cmds("brilho 40"), vec![Cmd::Brightness(40)]);
        assert_eq!(cmds("brilho 2 70"), vec![Cmd::BrightnessOn(2, 70)]);
        assert_eq!(cmds("brilho monitor 3 10"), vec![Cmd::BrightnessOn(3, 10)]);
        assert_eq!(cmds("Volume 25%"), vec![Cmd::Volume(25)]);
        assert_eq!(cmds("timer 15"), vec![Cmd::Timer(15)]);
        assert_eq!(cmds("foco 50"), vec![Cmd::Focus(50)]);
        assert_eq!(cmds("tema escuro"), vec![Cmd::Theme { light: false }]);
        assert_eq!(cmds("tema midnight"), vec![Cmd::VitralTheme("pronto:meia_noite".into())]);
        assert_eq!(cmds("tema oled"), vec![Cmd::VitralTheme("pronto:oled".into())]);
        assert_eq!(cmds("conta-gotas"), vec![Cmd::Eyedropper]);
        assert_eq!(cmds("lupa"), vec![Cmd::Magnifier]);
        assert_eq!(cmds("renomear Férias #"), vec![Cmd::Rename("Férias #".into())]);
        assert_eq!(cmds("renomear desfazer"), vec![Cmd::RenameUndo]);
        assert_eq!(cmds("duplicados"), vec![Cmd::Duplicates]);
        assert_eq!(cmds("o que ocupa espaço"), vec![Cmd::Storage]);
        assert_eq!(cmds("internet"), vec![Cmd::NetStatus]);
        assert_eq!(cmds("favoritar"), vec![Cmd::FavToggle]);
        assert_eq!(cmds("nota flutuante Comprar pão"), vec![Cmd::Sticky("Comprar pão".into())]);
        assert_eq!(cmds("post-it"), vec![Cmd::Sticky(String::new())]);
        assert_eq!(cmds("régua"), vec![Cmd::Ruler]);
        assert_eq!(cmds("explorador"), vec![Cmd::Explorer]);
        assert_eq!(cmds("celular https://exemplo.com"), vec![Cmd::PhoneSend("https://exemplo.com".into())]);
        assert_eq!(cmds("enviar ao celular Oi, tudo bem?"), vec![Cmd::PhoneSend("Oi, tudo bem?".into())]);
        assert_eq!(cmds("на телефон привет"), vec![Cmd::PhoneSend("привет".into())]);
        assert_eq!(cmds("发送到手机 你好"), vec![Cmd::PhoneSend("你好".into())]);
        assert_eq!(cmds("janelas"), vec![Cmd::Overview]);
        assert_eq!(cmds("modo leitura"), vec![Cmd::Reading]);
        assert_eq!(cmds("converter webp"), vec![Cmd::Convert]);
        assert_eq!(cmds("monitor 2"), vec![Cmd::Monitor(2)]);
        assert_eq!(cmds("traduzir"), vec![Cmd::Translate]);
        assert_eq!(cmds("resumir"), vec![Cmd::AiText(0)]);
        assert_eq!(cmds("corrigir"), vec![Cmd::AiText(1)]);
        assert_eq!(cmds("ia"), vec![Cmd::AiText(usize::MAX)]);
        assert_eq!(cmds("transparência 70"), vec![Cmd::Opacity(70)]);
        assert_eq!(cmds("desligar em 30"), vec![Cmd::PowerIn { minutes: 30, sleep: false }]);
        assert_eq!(cmds("suspender 10 min"), vec![Cmd::PowerIn { minutes: 10, sleep: true }]);
        assert_eq!(cmds("desligar cancelar"), vec![Cmd::CancelPower]);
        assert_eq!(cmds("acordado 60"), vec![Cmd::Awake(60)]);
        assert_eq!(cmds("acordado off"), vec![Cmd::Awake(0)]);
        assert_eq!(cmds("qr https://exemplo.com/A"), vec![Cmd::Qr("https://exemplo.com/A".into())]);
        assert!(cmds("brilho 400").is_empty());
        assert!(cmds("spotify").is_empty());
    }

    #[test]
    fn colors_and_ratios_are_ready_to_copy() {
        assert_eq!(copies("cor #C8A96B"), vec!["#C8A96B", "rgb(200, 169, 107)", "hsl(40, 46%, 60%)"]);
        assert_eq!(copies("#fff")[0], "#FFFFFF");
        assert_eq!(copies("rgb(0, 0, 0)")[0], "#000000");
        assert!(copies("123456").is_empty(), "só números não é cor");
        assert_eq!(copies("1920x1080"), vec!["16:9"]);
        assert_eq!(copies("1920x1080 1280"), vec!["16:9", "1280 × 720"]);
        assert_eq!(copies("1080x1920 h1280")[1], "720 × 1280");
    }

    #[test]
    fn tools_for_the_last_copied_text() {
        let clip = "Veja https://exemplo.com/a, e www.site.org. Cor #c8a96b e #fff; fale com ana@ex.com.br";
        let pastes = |q: &str| parse(q, Some(clip)).into_iter().filter_map(|o| if let Out::Paste { text, .. } = o { Some(text) } else { None }).collect::<Vec<_>>();
        let copies = |q: &str| parse(q, Some(clip)).into_iter().filter_map(|o| if let Out::Copy { text, .. } = o { Some(text) } else { None }).collect::<Vec<_>>();
        assert_eq!(copies("links"), ["https://exemplo.com/a", "www.site.org"]);
        assert_eq!(copies("cores"), ["#C8A96B", "#FFF"]);
        assert_eq!(copies("emails"), ["ana@ex.com.br"]);
        assert_eq!(parse("maiusculas", Some("olá mundo")).len(), 1);
        assert_eq!(pastes("maiúsculas").len(), 1);
        assert_eq!(parse("titulo", Some("olá MUNDO-novo")).into_iter().find_map(|o| if let Out::Paste { text, .. } = o { Some(text) } else { None }).unwrap(), "Olá Mundo-Novo");
        assert_eq!(parse("uma linha", Some(" a\n  b \n")).into_iter().find_map(|o| if let Out::Paste { text, .. } = o { Some(text) } else { None }).unwrap(), "a b");
        assert_eq!(cmds("privado 30"), vec![Cmd::Private(30)]);
        assert_eq!(cmds("caminho"), vec![Cmd::CopyPaths]);
        assert_eq!(cmds("print 5"), vec![Cmd::Snip(5)]);
        assert_eq!(cmds("ocr"), vec![Cmd::Ocr(None)]);
        assert_eq!(cmds("fixar print"), vec![Cmd::PinImage(None)]);
        assert_eq!(cmds("editar grupos"), vec![Cmd::DeskEditGroups]);
        assert_eq!(cmds("área temporária"), vec![Cmd::DeskTemp]);
        assert_eq!(cmds("grupo virtual Trabalho"), vec![Cmd::VGroupNew("Trabalho".into())]);
        assert_eq!(cmds("grupo virtual"), vec![Cmd::VGroupNew(String::new())]);
        assert_eq!(cmds("gravar tela"), vec![Cmd::Record(false), Cmd::Record(true)]);
        assert_eq!(cmds("gif"), vec![Cmd::Record(true), Cmd::Record(false)]);
        assert_eq!(cmds("parar gravação"), vec![Cmd::RecordStop]);
        assert_eq!(cmds("anotar"), vec![Cmd::Annotate(None)]);
        assert_eq!(cmds("organizar area de trabalho"), vec![Cmd::DeskOrganize]);
        assert_eq!(cmds("papel de parede panoramico"), vec![Cmd::WallSpan]);
        assert_eq!(cmds("live wallpaper"), vec![Cmd::WallLive]);
        assert_eq!(cmds("papel de parede animado"), vec![Cmd::WallLive]);
        assert_eq!(cmds("papel de parede monitor 2"), vec![Cmd::WallOn(2)]);
        assert_eq!(cmds("esconder ícones"), vec![Cmd::DeskIcons(Some(false))]);
        assert_eq!(cmds("area de trabalho").len(), 4);
        assert!(parse("spotify", Some(clip)).is_empty());
    }

    #[test]
    fn cities_by_name_or_alias() {
        assert_eq!(find_cities("tok")[0].0, "Tóquio");
        assert_eq!(find_cities("tokyo")[0].0, "Tóquio");
        assert_eq!(find_cities("nyc")[0].0, "Nova York");
        assert_eq!(find_cities("").len(), 5);
    }
}
