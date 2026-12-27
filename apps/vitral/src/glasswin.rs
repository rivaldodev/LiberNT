//! Janela de vidro simples, reaproveitada pela barra superior, pelos painéis e pelas
//! miniaturas do dock. Criada quando precisa e destruída ao fechar (não gasta nada fechada).

use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush;
use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_OR, SetWindowRgn};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

use vitral_glass::capture::Capture;
use vitral_glass::{GlassParams, GlassRenderer, Quality, ShapeRect};
use vitral_render::{Gpu, Surface};

use crate::draw;
use crate::text::Fonts;

pub const CLASS_NAME: PCWSTR = w!("VitralNTPainel");

pub struct GlassWin {
    pub hwnd: HWND,
    /// Retângulo da janela na tela (pixels).
    pub rect: RECT,
    pub scale: f32,
    surface: Surface,
    glass: GlassRenderer,
    pub brush: ID2D1SolidColorBrush,
    pub fonts: Fonts,
    pub params: GlassParams,
    pub bg_dirty: bool,
    pub last_bg: Instant,
    region: Option<(i32, i32, i32, i32, i32)>,
    region_many: Option<u64>,
    whole: bool,
    /// De qual parte do Vitral é este vidro (cada parte liga ou desliga o fundo ao vivo).
    pub kind: crate::appearance::Surface,
    /// Fica por cima das outras janelas (painéis); as Configurações não.
    topmost: bool,
    /// Fundo do Windows atrás do vidro (só com o "vidro leve" ligado).
    light: crate::lightglass::Slot,
    /// Sem tema nem vidro: só a cor dos parâmetros (fundo escurecido da visão das janelas).
    pub plain: bool,
    /// Ganha o tom da capa enquanto a música toca (Central de controle).
    pub music_tint: bool,
}

/// Parâmetros do vidro dos painéis: escuro o bastante para o texto branco.
pub fn panel_params(radius: f32) -> GlassParams {
    let mut p = GlassParams::default();
    p.corner_radius = radius;
    p.tint = [0.05, 0.055, 0.07, 0.5];
    p.body_alpha = 0.92;
    p.shadow_opacity = 0.0;
    p.refraction = 10.0;
    p.edge_width = 10.0;
    p.cursor_radius = 70.0;
    p.cursor_intensity = 0.05;
    p
}

impl GlassWin {
    /// `activate`: a janela recebe o foco (painéis que fecham ao clicar fora).
    pub fn new(gpu: &Gpu, rect: RECT, scale: f32, activate: bool, prints: bool, params: GlassParams) -> windows_core::Result<Self> {
        Self::new_class(CLASS_NAME, gpu, rect, scale, activate, prints, params)
    }

    /// Igual a `new`, com outra classe de janela (o menu usa a sua).
    pub fn new_class(class: PCWSTR, gpu: &Gpu, rect: RECT, scale: f32, activate: bool, prints: bool, params: GlassParams) -> windows_core::Result<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let mut ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
            if !activate {
                ex |= WS_EX_NOACTIVATE;
            }
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            let hwnd = CreateWindowExW(ex, class, w!("VitralNT"), WS_POPUP, rect.left, rect.top, w, h, None, None, Some(hinst.into()), None)?;
            if !prints {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            let made = (|| -> windows_core::Result<_> {
                let surface = Surface::new(gpu, hwnd, w.max(1) as u32, h.max(1) as u32)?;
                let glass = GlassRenderer::new(gpu)?;
                let brush = gpu.d2d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
                let fonts = Fonts::new(&gpu.dwrite, scale)?;
                Ok((surface, glass, brush, fonts))
            })();
            let (surface, glass, brush, fonts) = match made {
                Ok(v) => v,
                Err(e) => {
                    let _ = DestroyWindow(hwnd);
                    return Err(e);
                }
            };
            Ok(Self {
                hwnd,
                rect,
                scale,
                surface,
                glass,
                brush,
                fonts,
                params,
                bg_dirty: true,
                last_bg: Instant::now() - std::time::Duration::from_secs(1),
                region: None,
                region_many: None,
                whole: false,
            kind: crate::appearance::Surface::Panels,
            topmost: true,
            light: Default::default(),
            plain: false,
            music_tint: false,
            })
        }
    }

    /// Deixa de ficar por cima de tudo (janela comum, como as Configurações).
    pub fn set_topmost(&mut self, on: bool) {
        self.topmost = on;
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    pub fn show(&self, activate: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if activate {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
    }

    /// Mostra com entrada suave (esmaece e cresce a partir de `ox`, `oy`, frações da janela).
    pub fn show_animated(&self, activate: bool, ox: f32, oy: f32) {
        if !crate::appearance::reduced_motion() {
            let _ = self.surface.animate_in(ox, oy, 0.95, if oy < 0.5 { -8.0 } else { 12.0 } * self.scale, 0.24);
        }
        self.show(activate);
    }

    /// Começa a sumir (esmaece e encolhe pelo compositor); quem chama guarda a janela viva
    /// até o fim (ver `fadeout`). Devolve quanto tempo leva.
    pub fn animate_out(&self, ox: f32, oy: f32) -> Option<std::time::Duration> {
        if crate::appearance::reduced_motion() {
            return None;
        }
        let secs = 0.15;
        self.surface.animate_out(ox, oy, 0.94, secs).ok()?;
        self.light.fade_out(secs * 0.8);
        Some(std::time::Duration::from_secs_f32(secs + 0.02))
    }

    /// Some sem fechar a janela; devolve quanto tempo leva. `reappear` traz de volta.
    pub fn vanish(&self) -> std::time::Duration {
        let secs = if crate::appearance::reduced_motion() { 0.01 } else { 0.15 };
        let _ = self.surface.animate_out(0.5, 0.0, 1.0, secs);
        self.light.fade_out(secs * 0.8);
        std::time::Duration::from_secs_f32(secs + 0.02)
    }

    pub fn reappear(&mut self) {
        let still = crate::appearance::reduced_motion();
        let _ = self.surface.animate_in(0.5, 0.0, 1.0, if still { 0.0 } else { -8.0 * self.scale }, if still { 0.01 } else { 0.2 });
        self.light = Default::default();
        self.region = None;
        self.region_many = None;
        self.bg_dirty = true;
    }

    /// A janela inteira recebe o mouse, não só as formas de vidro.
    pub fn set_whole(&mut self, on: bool) {
        self.whole = on;
        self.region = None;
        self.region_many = None;
    }

    /// Escondida: só as `h` primeiras linhas (invisíveis) continuam sentindo o mouse.
    pub fn keep_strip(&mut self, h: i32) {
        self.region = None;
        self.region_many = None;
        unsafe {
            SetWindowRgn(self.hwnd, Some(CreateRectRgn(0, 0, self.rect.right - self.rect.left, h)), false);
        }
    }

    /// Só esmaece ao aparecer (sem crescer). Chame antes de `show`.
    pub fn fade_in(&self, secs: f32) {
        if !crate::appearance::reduced_motion() {
            let _ = self.surface.animate_in(0.5, 0.5, 1.0, 0.0, secs / 0.7);
        }
    }

    /// Parâmetros do vidro deste quadro, já com o tema, a música e o vidro leve.
    fn look(&mut self, shapes: &[ShapeRect], live: bool) -> GlassParams {
        if self.plain {
            return self.params;
        }
        let mut params = crate::appearance::rendered(self.params);
        if self.music_tint {
            crate::musictint::apply(&mut params);
        }
        let want = !live && crate::lightglass::on() && crate::appearance::live_glass(self.kind);
        if self.light.update(self.hwnd, want, shapes, params.corner_radius * self.scale, 0.2) {
            crate::lightglass::tint(&mut params);
        }
        params
    }

    pub fn size_px(&self) -> (f32, f32) {
        ((self.rect.right - self.rect.left) as f32, (self.rect.bottom - self.rect.top) as f32)
    }

    /// Muda de lugar/tamanho (pixels de tela).
    pub fn move_to(&mut self, gpu: &Gpu, rect: RECT) -> windows_core::Result<()> {
        if rect == self.rect {
            return Ok(());
        }
        let resize = (rect.right - rect.left, rect.bottom - rect.top) != (self.rect.right - self.rect.left, self.rect.bottom - self.rect.top);
        self.rect = rect;
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(if self.topmost { HWND_TOPMOST } else { HWND_NOTOPMOST }), rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, SWP_NOACTIVATE);
        }
        if resize {
            self.surface.resize(gpu, (rect.right - rect.left).max(1) as u32, (rect.bottom - rect.top).max(1) as u32)?;
        }
        self.region = None;
        if self.whole {
            self.region_many = None;
        }
        self.bg_dirty = true;
        Ok(())
    }

    pub fn set_scale(&mut self, gpu: &Gpu, scale: f32) -> windows_core::Result<()> {
        if (scale - self.scale).abs() > 0.001 {
            self.scale = scale;
            self.fonts = Fonts::new(&gpu.dwrite, scale)?;
        }
        Ok(())
    }

    /// Várias formas: só elas recebem cliques; entre elas o clique passa adiante.
    fn apply_region_many(&mut self, shapes: &[ShapeRect]) {
        if self.whole {
            if self.region_many != Some(u64::MAX) {
                self.region_many = Some(u64::MAX);
                self.region = None;
                unsafe {
                    SetWindowRgn(self.hwnd, Some(CreateRectRgn(0, 0, self.rect.right - self.rect.left, self.rect.bottom - self.rect.top)), false);
                }
            }
            return;
        }
        let r = (self.params.corner_radius * self.scale * 2.0) as i32;
        let mut key: u64 = 1469598103934665603;
        for sh in shapes {
            for v in [sh.x as i32, sh.y as i32, sh.w as i32, sh.h as i32] {
                key = (key ^ v as u32 as u64).wrapping_mul(1099511628211);
            }
        }
        key ^= r as u64;
        if self.region_many == Some(key) {
            return;
        }
        self.region_many = Some(key);
        self.region = None;
        unsafe {
            let all = CreateRectRgn(0, 0, 0, 0);
            // O recorte do Windows é serrilhado (sem meio-tom): fica uns pixels por fora do
            // vidro para não cortar a borda suave nem o filete de luz (antes as pontas das
            // pílulas ficavam achatadas, com um degrau onde a curva encontra a reta).
            let m = (2.0 * self.scale).ceil() as i32;
            for sh in shapes {
                let (x, y, w, h) = (sh.x.floor() as i32, sh.y.floor() as i32, sh.w.ceil() as i32, sh.h.ceil() as i32);
                let one = CreateRoundRectRgn(x - m, y - m, x + w + m + 2, y + h + m + 2, r + 2 * m, r + 2 * m);
                CombineRgn(Some(all), Some(all), Some(one), RGN_OR);
                let _ = DeleteObject(one.into());
            }
            SetWindowRgn(self.hwnd, Some(all), false);
        }
    }

    /// Desenha várias formas de vidro e depois o conteúdo (por cima de tudo).
    pub fn draw_many(
        &mut self,
        gpu: &Gpu,
        capture: Option<&Capture>,
        quality: Quality,
        shapes: &[ShapeRect],
        cursor: Option<(f32, f32)>,
        content: impl FnOnce(&draw::Ctx),
    ) -> windows_core::Result<()> {
        self.apply_region_many(shapes);
        let capture = capture.filter(|_| crate::appearance::live_glass(self.kind));
        let live = capture.is_some();
        // O fundo desfocado cobre a área de todas as formas juntas.
        let l = shapes.iter().map(|s| s.x).fold(f32::MAX, f32::min);
        let t = shapes.iter().map(|s| s.y).fold(f32::MAX, f32::min);
        let r = shapes.iter().map(|s| s.x + s.w).fold(f32::MIN, f32::max);
        let b = shapes.iter().map(|s| s.y + s.h).fold(f32::MIN, f32::max);
        let union = ShapeRect { x: l, y: t, w: r - l, h: b - t };
        if let (true, Some(cap), false) = (self.bg_dirty, capture, shapes.is_empty()) {
            if let Some((srv, mapping)) = cap.mirror() {
                let r = self.shape_screen(union);
                let mon = mapping.monitor;
                let region = RECT { left: r.left.max(mon.left), top: r.top.max(mon.top), right: r.right.min(mon.right), bottom: r.bottom.min(mon.bottom) };
                if region.right > region.left && region.bottom > region.top {
                    self.glass.update_background(gpu, &srv, &mapping, region, quality)?;
                }
                self.bg_dirty = false;
                self.last_bg = Instant::now();
            }
        }
        let (w, h) = (self.surface.width, self.surface.height);
        let params = self.look(shapes, live);
        self.glass.composite_many(gpu, self.surface.rtv(), w, h, (self.rect.left, self.rect.top), shapes, cursor, &params, live, self.scale);
        let d2d = &gpu.d2d;
        unsafe {
            d2d.SetTarget(self.surface.d2d_target());
            d2d.BeginDraw();
            let ctx = draw::Ctx { d2d, brush: &self.brush, fonts: &self.fonts, scale: self.scale, alpha: 1.0 };
            content(&ctx);
            let end = d2d.EndDraw(None, None);
            d2d.SetTarget(None);
            end?;
        }
        self.surface.present()?;
        if let Some(c) = capture {
            c.note_present();
        }
        Ok(())
    }

    /// Só a forma recebe cliques (o resto passa para o que está atrás).
    fn apply_region(&mut self, shape: ShapeRect) {
        let r = (self.params.corner_radius * self.scale * 2.0) as i32;
        let key = (shape.x as i32, shape.y as i32, shape.w as i32, shape.h as i32, r);
        if self.region == Some(key) {
            return;
        }
        self.region = Some(key);
        self.region_many = None;
        unsafe {
            let rgn = if r > 0 {
                // Uns pixels por fora do vidro: o recorte serrilhado não corta a borda suave.
                let m = (2.0 * self.scale).ceil() as i32;
                CreateRoundRectRgn(key.0 - m, key.1 - m, key.0 + key.2 + m + 2, key.1 + key.3 + m + 2, r + 2 * m, r + 2 * m)
            } else {
                CreateRectRgn(key.0, key.1, key.0 + key.2, key.1 + key.3)
            };
            SetWindowRgn(self.hwnd, Some(rgn), false);
        }
    }

    /// Retângulo na tela atrás da forma (para a captura do fundo).
    pub fn shape_screen(&self, shape: ShapeRect) -> RECT {
        let pad = (24.0 * self.scale) as i32;
        RECT {
            left: self.rect.left + shape.x as i32 - pad,
            top: self.rect.top + shape.y as i32 - pad,
            right: self.rect.left + (shape.x + shape.w) as i32 + pad,
            bottom: self.rect.top + (shape.y + shape.h) as i32 + pad,
        }
    }

    /// Desenha o vidro na forma `shape` (pixels da janela) e depois o conteúdo.
    pub fn draw(
        &mut self,
        gpu: &Gpu,
        capture: Option<&Capture>,
        quality: Quality,
        shape: ShapeRect,
        cursor: Option<(f32, f32)>,
        content: impl FnOnce(&draw::Ctx),
    ) -> windows_core::Result<()> {
        self.apply_region(shape);
        let capture = capture.filter(|_| crate::appearance::live_glass(self.kind));
        let live = capture.is_some();
        if let (true, Some(cap)) = (self.bg_dirty, capture) {
            if let Some((srv, mapping)) = cap.mirror() {
                let r = self.shape_screen(shape);
                let mon = mapping.monitor;
                let region = RECT { left: r.left.max(mon.left), top: r.top.max(mon.top), right: r.right.min(mon.right), bottom: r.bottom.min(mon.bottom) };
                if region.right > region.left && region.bottom > region.top {
                    self.glass.update_background(gpu, &srv, &mapping, region, quality)?;
                }
                self.bg_dirty = false;
                self.last_bg = Instant::now();
            }
        }
        let (w, h) = (self.surface.width, self.surface.height);
        let params = self.look(&[shape], live);
        self.glass.composite(gpu, self.surface.rtv(), w, h, (self.rect.left, self.rect.top), shape, cursor, &params, live, self.scale);
        let d2d = &gpu.d2d;
        unsafe {
            d2d.SetTarget(self.surface.d2d_target());
            d2d.BeginDraw();
            let ctx = draw::Ctx { d2d, brush: &self.brush, fonts: &self.fonts, scale: self.scale, alpha: 1.0 };
            content(&ctx);
            let end = d2d.EndDraw(None, None);
            d2d.SetTarget(None);
            end?;
        }
        self.surface.present()?;
        if let Some(c) = capture {
            c.note_present();
        }
        Ok(())
    }

    pub fn waitable(&self) -> windows::Win32::Foundation::HANDLE {
        self.surface.waitable()
    }
}

impl Drop for GlassWin {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
