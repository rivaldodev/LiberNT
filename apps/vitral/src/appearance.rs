//! Materiais, cores de estado e preferências visuais compartilhadas.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering::Relaxed};

use vitral_core::settings::Settings;
use vitral_glass::GlassParams;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::BOOL;

pub const SUCCESS: (f32, f32, f32) = (0.40, 0.85, 0.63);
pub const ATTENTION: (f32, f32, f32) = (1.0, 0.67, 0.34);
pub const DANGER: (f32, f32, f32) = (1.0, 0.43, 0.46);

static HIGH_CONTRAST: AtomicBool = AtomicBool::new(false);
static REDUCED_MOTION: AtomicBool = AtomicBool::new(false);
static THEME: AtomicU8 = AtomicU8::new(0);
static LIGHT: AtomicBool = AtomicBool::new(false);
/// Troca animada entre claro e escuro: de onde partiu (0 escuro, 1 claro) e quando começou.
static FADE: Mutex<Option<(std::time::Instant, f32)>> = Mutex::new(None);
/// Já leu o modo uma vez? (A primeira leitura, ao abrir, não anima.)
static LOOK_READ: AtomicBool = AtomicBool::new(false);
/// Duração da troca de claro para escuro (e vice-versa).
const FADE_MS: f32 = 520.0;
/// Cor de destaque em 0xRRGGBB.
static ACCENT_RGB: AtomicU32 = AtomicU32::new(0x4A8FFF);
/// Tema instalado pelo usuário (arquivo em `%APPDATA%\Vitral\temas`), aplicado por cima do tema base.
static CUSTOM: Mutex<Option<CustomTheme>> = Mutex::new(None);

/// Ajustes de um tema instalado. Tudo é opcional: o que faltar fica como no tema base.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CustomTheme {
    pub name: String,
    pub base: Option<Theme>,
    pub tint: Option<[f32; 3]>,
    pub opacity: Option<f32>,
    pub corners: Option<f32>,
    pub refraction: Option<f32>,
    pub shine: Option<f32>,
    pub grain: Option<f32>,
    pub saturation: Option<f32>,
    pub accent: Option<u32>,
}

impl CustomTheme {
    /// Lê o texto de um arquivo de tema (linhas `chave = valor`, `#` comenta).
    pub fn parse(name: &str, text: &str) -> CustomTheme {
        let mut t = CustomTheme { name: name.to_string(), ..Default::default() };
        let num = |v: &str| v.trim().replace(',', ".").parse::<f32>().ok();
        for line in text.lines() {
            let line = line.trim().trim_start_matches('\u{feff}');
            if line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim().to_lowercase().as_str() {
                "base" => t.base = Theme::ALL.into_iter().find(|x| x.key() == v),
                "cor" => t.tint = parse_color(v).map(|c| [((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0]),
                "opacidade" => t.opacity = num(v).map(|x| x.clamp(0.0, 1.0)),
                "cantos" => t.corners = num(v).map(|x| x.clamp(-20.0, 20.0)),
                "refracao" | "refração" => t.refraction = num(v).map(|x| x.clamp(0.0, 3.0)),
                "brilho" => t.shine = num(v).map(|x| x.clamp(0.0, 3.0)),
                "granulado" => t.grain = num(v).map(|x| x.clamp(0.0, 0.3)),
                "saturacao" | "saturação" => t.saturation = num(v).map(|x| x.clamp(0.0, 3.0)),
                "destaque" => t.accent = parse_color(v),
                _ => {}
            }
        }
        t
    }

    fn apply(&self, p: &mut GlassParams) {
        if let Some(c) = self.tint {
            p.tint = [c[0], c[1], c[2], p.tint[3]];
            p.static_tint = [c[0] * 0.5 + 0.02, c[1] * 0.5 + 0.02, c[2] * 0.5 + 0.025];
        }
        if let Some(a) = self.opacity {
            p.tint[3] = a;
        }
        if let Some(c) = self.corners {
            p.corner_radius = (p.corner_radius + c).max(0.0);
        }
        if let Some(r) = self.refraction {
            p.refraction *= r;
            p.chroma *= r;
        }
        if let Some(s) = self.shine {
            p.rim_intensity *= s;
            p.light1.intensity *= s;
            p.light2.intensity *= s;
        }
        if let Some(g) = self.grain {
            p.grain = g;
        }
        if let Some(s) = self.saturation {
            p.saturation = s;
        }
    }
}

/// `#RRGGBB` ou `R G B` (0 a 255) → 0xRRGGBB.
fn parse_color(v: &str) -> Option<u32> {
    let v = v.trim();
    if let Some(h) = v.strip_prefix('#') {
        return (h.len() == 6).then(|| u32::from_str_radix(h, 16).ok()).flatten();
    }
    let n: Vec<u32> = v.split(|c: char| c == ' ' || c == ',' || c == ';').filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect();
    (n.len() == 3 && n.iter().all(|x| *x <= 255)).then(|| n[0] << 16 | n[1] << 8 | n[2])
}

/// Pasta dos temas instalados.
pub fn themes_dir() -> std::path::PathBuf {
    vitral_core::paths::data_dir().join("temas")
}

/// Nomes dos temas instalados (arquivos `.ini` da pasta), em ordem.
pub fn installed_themes() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(themes_dir())
        .map(|r| {
            r.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("ini")))
                .filter_map(|e| e.path().file_stem().map(|s| s.to_string_lossy().into_owned()))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|s| s.to_lowercase());
    v
}

/// Cria a pasta dos temas com um exemplo comentado (só se ainda não existir nenhum).
pub fn ensure_theme_example() -> std::path::PathBuf {
    let dir = themes_dir();
    let _ = std::fs::create_dir_all(&dir);
    if installed_themes().is_empty() {
        let _ = std::fs::write(dir.join("Pôr do sol.ini"), THEME_EXAMPLE);
    }
    dir
}

const THEME_EXAMPLE: &str = "# Tema do VitralNT. Copie este arquivo, mude o nome e os valores.\r\n# Tudo é opcional; o que faltar fica igual ao tema base.\r\n\r\n# base: vidro_liquido, vidro, acrilico, suave ou preto\r\nbase = vidro_liquido\r\n# cor do vidro: #RRGGBB ou R G B\r\ncor = #3A1E2E\r\n# quanto da cor aparece (0 a 1)\r\nopacidade = 0.42\r\n# cantos: soma ao arredondado (pode ser negativo)\r\ncantos = 2\r\n# refração e brilho da borda: 1 = normal\r\nrefracao = 1.1\r\nbrilho = 1.2\r\n# granulado (0 a 0,3) e saturação do fundo (1 = normal)\r\ngranulado = 0.02\r\nsaturacao = 1.3\r\n# cor de destaque (botões, seleção)\r\ndestaque = #FF8A5B\r\n";

/// Ajustes do editor visual, por cima de qualquer tema: (chave na configuração, padrão).
/// Refração, opacidade, borda, reflexos, granulação e sombras multiplicam; cantos somam (px).
pub const TWEAKS: [(&str, f32); 7] = [
    ("ajuste_refracao", 1.0),
    ("ajuste_opacidade", 1.0),
    ("ajuste_borda", 1.0),
    ("ajuste_reflexos", 1.0),
    ("ajuste_granulacao", 1.0),
    ("ajuste_sombras", 1.0),
    ("ajuste_cantos", 0.0),
];
static TWEAK: Mutex<[f32; 7]> = Mutex::new([1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0]);

fn apply_tweaks(p: &mut GlassParams) {
    let Ok(t) = TWEAK.lock() else { return };
    let [refr, opac, edge, shine, grain, shadow, corners] = *t;
    p.refraction *= refr;
    p.chroma *= refr;
    p.tint[3] = (p.tint[3] * opac).clamp(0.0, 1.0);
    p.rim_intensity *= edge;
    p.light1.intensity *= shine;
    p.light2.intensity *= shine;
    p.cursor_intensity *= shine;
    p.grain = (p.grain * grain + if grain > 1.0 { 0.02 * (grain - 1.0) } else { 0.0 }).clamp(0.0, 0.3);
    p.shadow_opacity *= shadow;
    p.corner_radius = (p.corner_radius + corners).max(0.0);
}

/// Temas prontos do Vitral (mesmo formato dos instalados). Salvos na configuração como `pronto:<chave>`.
pub const PRESETS: [(&str, &str, &str); 8] = [
    ("cristal", "Crystal Clear", "base = vidro_liquido\ncor = #F4F8FF\nopacidade = 0.10\nrefracao = 1.4\nbrilho = 1.4\ngranulado = 0\nsaturacao = 1.15\ndestaque = #5AA9FF"),
    ("meia_noite", "Midnight", "base = vidro\ncor = #0B1230\nopacidade = 0.62\nrefracao = 0.9\nbrilho = 0.9\nsaturacao = 1.1\ndestaque = #7C8CFF"),
    ("grafite", "Graphite", "base = acrilico\ncor = #2A2C30\nopacidade = 0.55\nrefracao = 0.6\nbrilho = 0.7\ngranulado = 0.03\nsaturacao = 0.6\ndestaque = #A0A7B4"),
    ("geada", "Frost", "base = acrilico\ncor = #DDEBF5\nopacidade = 0.35\nrefracao = 0.8\nbrilho = 1.1\ngranulado = 0.06\nsaturacao = 0.85\ndestaque = #69C3E8"),
    ("aurora", "Aurora", "base = vidro_liquido\ncor = #1A2C3A\nopacidade = 0.34\nrefracao = 1.2\nbrilho = 1.3\nsaturacao = 1.6\ndestaque = #4BE3B0"),
    ("obsidiana", "Obsidian", "base = vidro\ncor = #07070A\nopacidade = 0.78\ncantos = 2\nrefracao = 0.7\nbrilho = 1.2\nsaturacao = 0.9\ndestaque = #B48CFF"),
    ("minimo", "Minimal", "base = suave\ncor = #1C1D20\nopacidade = 0.70\ncantos = -4\nrefracao = 0\nbrilho = 0.4\ngranulado = 0\ndestaque = #E8E8E8"),
    ("oled", "OLED Black", "base = preto\ncor = #000000\nopacidade = 1\nrefracao = 0\nbrilho = 0.5\ngranulado = 0\ndestaque = #FFFFFF"),
];

/// Nome do tema em uso (o instalado, ou o nome do tema base).
pub fn theme_name() -> String {
    CUSTOM.lock().ok().and_then(|c| c.as_ref().map(|t| t.name.clone())).unwrap_or_else(|| theme().label().to_string())
}

/// Superfícies com o vidro ao vivo desligado (um bit por `Surface`).
static GLASS_OFF: AtomicU8 = AtomicU8::new(0);

/// Partes do Vitral cujo vidro ao vivo (com o fundo capturado) pode ser desligado.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Surface {
    Dock = 0,
    Bar = 1,
    Island = 2,
    Panels = 3,
    Widgets = 4,
}

impl Surface {
    pub const ALL: [Surface; 5] = [Surface::Dock, Surface::Bar, Surface::Island, Surface::Panels, Surface::Widgets];
    pub fn key(self) -> &'static str {
        match self {
            Surface::Dock => "vidro_dock",
            Surface::Bar => "vidro_barra",
            Surface::Island => "vidro_ilha",
            Surface::Panels => "vidro_paineis",
            Surface::Widgets => "vidro_widgets",
        }
    }
}

/// O vidro desta parte usa o fundo ao vivo? (Desligado: vidro estático, sem captura.)
pub fn live_glass(s: Surface) -> bool {
    GLASS_OFF.load(Relaxed) & (1 << s as u8) == 0
}

/// Temas do vidro. A ordem é a do botão nas configurações.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Theme {
    LiquidGlass = 0,
    Glass = 1,
    Acrylic = 2,
    Soft = 3,
    Black = 4,
}

impl Theme {
    pub const ALL: [Theme; 5] = [Theme::LiquidGlass, Theme::Glass, Theme::Acrylic, Theme::Soft, Theme::Black];

    /// Nome salvo na configuração.
    pub fn key(self) -> &'static str {
        match self {
            Theme::LiquidGlass => "vidro_liquido",
            Theme::Glass => "vidro",
            Theme::Acrylic => "acrilico",
            Theme::Soft => "suave",
            Theme::Black => "preto",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Theme::LiquidGlass => "Vidro Líquido",
            Theme::Glass => "Vidro",
            Theme::Acrylic => "Acrílico",
            Theme::Soft => "Suave",
            Theme::Black => "Preto",
        }
    }

    pub fn from_key(k: Option<&str>) -> Theme {
        Theme::ALL.into_iter().find(|t| Some(t.key()) == k).unwrap_or(Theme::LiquidGlass)
    }
}

pub fn theme() -> Theme {
    Theme::ALL[THEME.load(Relaxed) as usize % Theme::ALL.len()]
}

/// Modo claro (texto escuro sobre vidro claro). Durante a troca animada, o texto vira
/// no meio do caminho, quando o vidro já está meio claro (ou meio escuro).
pub fn light() -> bool {
    light_mix() >= 0.5
}

/// Quanto o vidro está claro agora: 0 escuro, 1 claro, e os valores do meio durante a troca.
pub fn light_mix() -> f32 {
    let target = if LIGHT.load(Relaxed) { 1.0 } else { 0.0 };
    let Ok(f) = FADE.lock() else { return target };
    match *f {
        Some((start, from)) => {
            let t = (start.elapsed().as_secs_f32() * 1000.0 / FADE_MS).clamp(0.0, 1.0);
            // Suave nas duas pontas (sem tranco ao começar nem ao chegar).
            let e = t * t * (3.0 - 2.0 * t);
            from + (target - from) * e
        }
        None => target,
    }
}

/// A troca entre claro e escuro ainda está acontecendo? (Quem desenha pede outro quadro.)
pub fn fading() -> bool {
    let Ok(mut f) = FADE.lock() else { return false };
    match *f {
        Some((start, _)) if start.elapsed().as_secs_f32() * 1000.0 < FADE_MS => true,
        Some(_) => {
            *f = None;
            false
        }
        None => false,
    }
}

/// Muda o modo; se mudou de verdade (e não é a primeira leitura), começa a troca animada.
fn set_light(on: bool) {
    let was_read = LOOK_READ.swap(true, Relaxed);
    let before = light_mix();
    let changed = LIGHT.swap(on, Relaxed) != on;
    if !changed {
        return;
    }
    if let Ok(mut f) = FADE.lock() {
        *f = if was_read && !reduced_motion() { Some((std::time::Instant::now(), before)) } else { None };
    }
}

/// O modo escolhido (sem contar a troca animada em andamento).
pub fn light_target() -> bool {
    LIGHT.load(Relaxed)
}

/// Cor de destaque atual (azul padrão, a do Windows ou tirada do papel de parede).
pub fn accent() -> (f32, f32, f32) {
    let c = ACCENT_RGB.load(Relaxed);
    (((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0)
}

/// O Windows está em modo claro para apps?
fn windows_light() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut v: u32 = 0;
    let mut n = 4u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows_core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            windows_core::w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut v as *mut u32).cast()),
            Some(&mut n),
        )
    };
    ok.is_ok() && v != 0
}

/// Cor de destaque do Windows (a das bordas e do menu Iniciar).
fn windows_accent() -> Option<u32> {
    let (mut c, mut opaque) = (0u32, BOOL(0));
    unsafe { windows::Win32::Graphics::Dwm::DwmGetColorizationColor(&mut c, &mut opaque).ok()? };
    Some(c & 0xFFFFFF)
}

/// Cor média do papel de parede do Windows, viva o bastante para servir de destaque.
fn wallpaper_accent() -> Option<u32> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    let mut buf = [0u16; 260];
    unsafe {
        SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, Some(buf.as_mut_ptr().cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).ok()?;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        return None;
    }
    let path = windows_core::HSTRING::from_wide(&buf[..len]);
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = wic.CreateDecoderFromFilename(&path, None, windows::Win32::Foundation::GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, 16, 16, WICBitmapInterpolationModeFant).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut px = [0u8; 16 * 16 * 4];
        conv.CopyPixels(std::ptr::null(), 16 * 4, &mut px).ok()?;
        // Média ponderada pela saturação: as cores vivas mandam mais que o cinza.
        let (mut r, mut g, mut b, mut wsum) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for p in px.chunks_exact(4) {
            let (pb, pg, pr) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
            let (mx, mn) = (pr.max(pg).max(pb), pr.min(pg).min(pb));
            let w = (mx - mn) + 0.02;
            r += pr * w;
            g += pg * w;
            b += pb * w;
            wsum += w;
        }
        Some(vivid(r / wsum, g / wsum, b / wsum))
    }
}

/// Deixa uma cor clara e saturada o bastante para ler sobre o vidro escuro.
fn vivid(r: f32, g: f32, b: f32) -> u32 {
    let mx = r.max(g).max(b).max(0.001);
    let mn = r.min(g).min(b);
    // Estica a saturação e leva o brilho para perto de 1.
    let k = 1.0 / mx;
    let (r, g, b) = (r * k, g * k, b * k);
    let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
    let boost = if sat < 0.35 { 0.35 / sat.max(0.05) } else { 1.0 };
    let pull = |c: f32| (1.0 - (1.0 - c) * boost.min(3.0)).clamp(0.25, 1.0);
    let (r, g, b) = (pull(r), pull(g), pull(b));
    ((r * 255.0) as u32) << 16 | ((g * 255.0) as u32) << 8 | (b * 255.0) as u32
}

/// Lê tema, modo e destaque das configurações (chamar ao abrir e quando mudarem).
pub fn refresh_look(settings: &Settings) {
    crate::lightglass::refresh(settings);
    let tema = settings.get("tema");
    let preset = tema.and_then(|t| t.strip_prefix("pronto:")).and_then(|k| PRESETS.iter().find(|p| p.0 == k)).map(|p| CustomTheme::parse(p.1, p.2));
    let custom = preset.or_else(|| {
        tema.and_then(|t| t.strip_prefix("pacote:")).and_then(|name| {
            let text = std::fs::read_to_string(themes_dir().join(format!("{name}.ini"))).ok()?;
            Some(CustomTheme::parse(name, &text))
        })
    });
    let base = custom.as_ref().and_then(|c| c.base).unwrap_or_else(|| Theme::from_key(settings.get("tema")));
    THEME.store(base as u8, Relaxed);
    let custom_accent = custom.as_ref().and_then(|c| c.accent);
    if let Ok(mut t) = TWEAK.lock() {
        for (i, (k, d)) in TWEAKS.iter().enumerate() {
            t[i] = settings.get(k).and_then(|v| v.parse().ok()).unwrap_or(*d);
        }
    }
    let num = |k: &str| settings.get(k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(1.0);
    vitral_ui::spring::set_motion(num("anim_velocidade"), num("anim_amortecimento"));
    if let Ok(mut c) = CUSTOM.lock() {
        *c = custom;
    }
    let off = Surface::ALL.iter().filter(|s| !settings.get_bool(s.key(), true)).fold(0u8, |m, s| m | 1 << *s as u8);
    GLASS_OFF.store(off, Relaxed);
    set_light(match settings.get("modo") {
        Some("claro") => true,
        Some("auto") => windows_light(),
        Some("sol") => crate::sunlight::is_day(settings),
        _ => false,
    });
    let accent = match settings.get("destaque") {
        Some("windows") => windows_accent().map(|c| vivid(((c >> 16) & 0xFF) as f32 / 255.0, ((c >> 8) & 0xFF) as f32 / 255.0, (c & 0xFF) as f32 / 255.0)),
        Some("papel") => wallpaper_accent(),
        _ => None,
    };
    ACCENT_RGB.store(custom_accent.or(accent).unwrap_or(0x4A8FFF), Relaxed);
}

pub fn refresh(settings: &Settings) {
    let mut contrast = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    let mut motion = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            contrast.cbSize,
            Some((&mut contrast as *mut HIGHCONTRASTW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let _ = SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut motion as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    HIGH_CONTRAST.store(
        settings.get_bool("contraste_alto", false) || contrast.dwFlags.contains(HCF_HIGHCONTRASTON),
        Relaxed,
    );
    REDUCED_MOTION.store(settings.get_bool("movimento_reduzido", false) || !motion.as_bool(), Relaxed);
}

pub fn high_contrast() -> bool {
    HIGH_CONTRAST.load(Relaxed)
}

pub fn reduced_motion() -> bool {
    REDUCED_MOTION.load(Relaxed)
}

pub fn rendered(mut p: GlassParams) -> GlassParams {
    match theme() {
        Theme::LiquidGlass => {}
        // Vidro fosco simples: sem refração nem cores na borda.
        Theme::Glass => {
            p.refraction = 0.0;
            p.chroma = 0.0;
            p.cursor_intensity = 0.0;
            p.rim_intensity *= 0.7;
        }
        // Acrílico: mais cor por cima e textura de grão.
        Theme::Acrylic => {
            p.refraction = 0.0;
            p.chroma = 0.0;
            p.grain = 0.05;
            p.tint = [0.10, 0.11, 0.14, 0.42];
            p.saturation = 1.6;
            p.cursor_intensity = 0.0;
        }
        // Suave: bordas e luzes discretas, cantos mais redondos.
        Theme::Soft => {
            p.refraction *= 0.35;
            p.chroma *= 0.2;
            p.rim_intensity *= 0.45;
            p.light1.intensity *= 0.5;
            p.light2.intensity *= 0.5;
            p.corner_radius += 4.0;
            p.shadow_opacity *= 0.6;
        }
        // Preto: corpo quase opaco.
        Theme::Black => {
            p.refraction = 0.0;
            p.chroma = 0.0;
            p.tint = [0.0, 0.0, 0.0, 0.88];
            p.static_tint = [0.02, 0.02, 0.025];
            p.body_alpha = 0.97;
            p.cursor_intensity = 0.0;
            p.light1.intensity *= 0.4;
            p.light2.intensity *= 0.3;
        }
    }
    if let Ok(c) = CUSTOM.lock() {
        if let Some(t) = c.as_ref() {
            t.apply(&mut p);
        }
    }
    apply_tweaks(&mut p);
    let mix = light_mix();
    if mix > 0.0 {
        // Claro: vidro leitoso. No meio da troca, mistura os dois (o vidro clareia ou escurece aos poucos).
        let lit_tint = [1.0, 1.0, 1.0, if theme() == Theme::Black { 0.92 } else { p.tint[3].max(0.10) + 0.42 }];
        let lit_static = [0.92, 0.93, 0.95];
        let mixf = |a: f32, b: f32| a + (b - a) * mix;
        for i in 0..4 {
            p.tint[i] = mixf(p.tint[i], lit_tint[i]);
        }
        for i in 0..3 {
            p.static_tint[i] = mixf(p.static_tint[i], lit_static[i]);
        }
        p.shadow_opacity *= mixf(1.0, 0.6);
    }
    if high_contrast() {
        p.static_tint = [0.012, 0.016, 0.024];
        p.body_alpha = 1.0;
        p.cursor_intensity = 0.0;
        p.grain = 0.0;
        p.rim_intensity = 0.24;
    }
    if reduced_motion() {
        p.cursor_intensity = 0.0;
    }
    p
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    #[test]
    fn presets_parse_with_a_base() {
        for p in PRESETS {
            let t = CustomTheme::parse(p.1, p.2);
            assert!(t.base.is_some() && t.tint.is_some() && t.accent.is_some(), "{}", p.1);
        }
    }

    #[test]
    fn custom_theme_reads_values_and_ignores_junk() {
        let t = CustomTheme::parse("X", "# c\nbase = acrilico\ncor = #102030\nopacidade = 0,5\ncantos = 40\nlixo\ndestaque = 255 128 0\n");
        assert_eq!(t.base, Some(Theme::Acrylic));
        assert_eq!(t.opacity, Some(0.5));
        assert_eq!(t.corners, Some(20.0));
        assert_eq!(t.accent, Some(0xFF8000));
        assert!((t.tint.unwrap()[0] - 16.0 / 255.0).abs() < 1e-4);
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("1 2 300"), None);
    }

    #[test]
    fn example_theme_is_valid() {
        let t = CustomTheme::parse("Pôr do sol", THEME_EXAMPLE);
        assert_eq!(t.base, Some(Theme::LiquidGlass));
        assert!(t.tint.is_some() && t.accent.is_some() && t.saturation.is_some());
    }
}
