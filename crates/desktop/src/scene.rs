//! Placa de vídeo, uma janela por monitor dentro da WorkerW e o desenho de cada quadro.

use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{BOOL, HSTRING, Interface, PCWSTR, w};
use windows_numerics::Matrix3x2;

use crate::Scene;

const VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wallpaper_vs.cso"));

/// O programa da placa de cada cena; só o da cena em uso é carregado.
fn pixel(scene: Scene) -> &'static [u8] {
    match scene {
        Scene::Aurora => include_bytes!(concat!(env!("OUT_DIR"), "/wallpaper_aurora.cso")),
        Scene::Waves => include_bytes!(concat!(env!("OUT_DIR"), "/wallpaper_waves.cso")),
        Scene::Stars => include_bytes!(concat!(env!("OUT_DIR"), "/wallpaper_stars.cso")),
        Scene::Lights => include_bytes!(concat!(env!("OUT_DIR"), "/wallpaper_lights.cso")),
        Scene::Silk => include_bytes!(concat!(env!("OUT_DIR"), "/wallpaper_silk.cso")),
    }
}
const CLASS: PCWSTR = w!("VitralNTPapelDeParede");

/// Bytes das imagens de tela do papel de parede (para o monitor de consumo).
pub static BYTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn chain_bytes(w: u32, h: u32) -> usize {
    w.max(1) as usize * h.max(1) as usize * 4 * 2
}

#[repr(C)]
struct Params {
    res: [f32; 2],
    origin: [f32; 2],
    span: [f32; 2],
    time: f32,
    pad: f32,
    c1: [f32; 4],
    c2: [f32; 4],
    c3: [f32; 4],
}

pub struct Gfx {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    pub d2d: ID2D1DeviceContext,
    dwrite: IDWriteFactory,
    dcomp: IDCompositionDevice,
    vs: ID3D11VertexShader,
    ps: std::cell::RefCell<Option<(Scene, ID3D11PixelShader)>>,
    cb: ID3D11Buffer,
}

impl Gfx {
    pub fn new() -> windows_core::Result<Self> {
        unsafe {
            let mut device = None;
            let mut ctx = None;
            let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1];
            let base = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            // O vídeo precisa de VIDEO_SUPPORT; placas sem decodificador ficam sem o modo vídeo.
            if D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), base | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, Some(&levels), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx)).is_err() {
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), base, Some(&levels), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx))?;
            }
            let device: ID3D11Device = device.unwrap();
            let ctx = ctx.unwrap();
            if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            let dxgi: IDXGIDevice = device.cast()?;
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let d2f: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d = d2f.CreateDevice(&dxgi)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let (mut vs, mut cb) = (None, None);
            device.CreateVertexShader(VS, None, Some(&mut vs))?;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of::<Params>() as u32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            device.CreateBuffer(&desc, None, Some(&mut cb))?;
            Ok(Self { device, ctx, factory, d2d, dwrite, dcomp, vs: vs.unwrap(), ps: Default::default(), cb: cb.unwrap() })
        }
    }

    fn pixel_shader(&self, scene: Scene) -> Option<ID3D11PixelShader> {
        let mut now = self.ps.borrow_mut();
        if now.as_ref().is_none_or(|p| p.0 != scene) {
            let mut ps = None;
            unsafe { self.device.CreatePixelShader(pixel(scene), None, Some(&mut ps)).ok()? };
            *now = Some((scene, ps?));
        }
        now.as_ref().map(|p| p.1.clone())
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    /// Cadeia de troca para composição: o tamanho do buffer não precisa ser o da tela.
    fn chain(&self, w: u32, h: u32, alpha: bool) -> windows_core::Result<(IDXGISwapChain1, ID2D1Bitmap1)> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w.max(1),
                Height: h.max(1),
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: if alpha { DXGI_ALPHA_MODE_PREMULTIPLIED } else { DXGI_ALPHA_MODE_IGNORE },
                ..Default::default()
            };
            let swap = self.factory.CreateSwapChainForComposition(&self.device, &desc, None)?;
            let surface: IDXGISurface = swap.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: if alpha { D2D1_ALPHA_MODE_PREMULTIPLIED } else { D2D1_ALPHA_MODE_IGNORE },
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            let target = self.d2d.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            Ok((swap, target))
        }
    }

    fn format(&self, size: f32, weight: DWRITE_FONT_WEIGHT) -> Option<IDWriteTextFormat> {
        unsafe {
            let f = self
                .dwrite
                .CreateTextFormat(w!("Segoe UI Variable Display"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("pt-br"))
                .or_else(|_| self.dwrite.CreateTextFormat(w!("Segoe UI"), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("pt-br")))
                .ok()?;
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Some(f)
        }
    }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn register() {
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

/// Monitores na ordem do Windows (retângulo, é o principal?).
pub fn monitors() -> Vec<(RECT, bool, HMONITOR)> {
    unsafe extern "system" fn each(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<(RECT, bool, HMONITOR)>) };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(h, &mut mi) }.as_bool() {
            out.push((mi.rcMonitor, mi.dwFlags & MONITORINFOF_PRIMARY != 0, h));
        }
        true.into()
    }
    let mut out = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn paint_scene(gfx: &Gfx, scene: Scene, rtv: &ID3D11RenderTargetView, size: (u32, u32), origin: [f32; 2], span: [f32; 2], time: f32) {
    let Some(ps) = gfx.pixel_shader(scene) else { return };
    let p = Params {
        res: [size.0 as f32, size.1 as f32],
        origin,
        span,
        time,
        pad: 0.0,
        c1: [0.020, 0.028, 0.085, 1.0],
        c2: [0.060, 0.190, 0.420, 1.0],
        c3: [0.470, 0.230, 0.720, 1.0],
    };
    unsafe {
        let c = &gfx.ctx;
        c.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
        c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: size.0 as f32, Height: size.1 as f32, MaxDepth: 1.0, ..Default::default() }]));
        c.UpdateSubresource(&gfx.cb, 0, None, &p as *const Params as *const _, 0, 0);
        c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        c.IASetInputLayout(None);
        c.VSSetShader(&gfx.vs, None);
        c.PSSetShader(&ps, None);
        c.PSSetConstantBuffers(0, Some(&[Some(gfx.cb.clone())]));
        c.Draw(3, 0);
        c.OMSetRenderTargets(None, None);
    }
}

/// Camada transparente dos widgets: só o tamanho do canto onde eles ficam, em resolução cheia.
struct Layer {
    swap: IDXGISwapChain1,
    target: ID2D1Bitmap1,
    _visual: IDCompositionVisual,
    /// Posição da camada na tela (pixels).
    x: f32,
    y: f32,
}

pub struct Screen {
    pub hwnd: HWND,
    pub rect: RECT,
    pub primary: bool,
    /// Pixels por DIP da tela (para os widgets).
    dpi: f32,
    swap: IDXGISwapChain1,
    rtv: ID3D11RenderTargetView,
    target: ID2D1Bitmap1,
    _comp: (IDCompositionTarget, IDCompositionVisual),
    layer: Option<Layer>,
    /// Tamanho do buffer (pode ser metade da tela no modo Aurora sem widgets).
    pub w: u32,
    pub h: u32,
    pub dirty: bool,
    /// Os widgets precisam ser redesenhados (a camada deles é separada do fundo).
    pub widgets_dirty: bool,
    image: Option<ID2D1Bitmap1>,
    /// Foto do widget de foto (caminho e imagem já no tamanho do cartão).
    photo: Option<(std::path::PathBuf, ID2D1Bitmap1)>,
    bytes: usize,
}

impl Screen {
    /// `widgets`: altura (DIP) da camada dos widgets, se este monitor mostra widgets.
    pub fn new(gfx: &Gfx, parent: HWND, rect: RECT, primary: bool, hmon: HMONITOR, buffer: (u32, u32), widgets: Option<f32>) -> windows_core::Result<Self> {
        register();
        let mut pt = [POINT { x: rect.left, y: rect.top }];
        unsafe {
            MapWindowPoints(None, Some(parent), &mut pt);
        }
        let (sw, sh) = ((rect.right - rect.left) as u32, (rect.bottom - rect.top) as u32);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                CLASS,
                w!("VitralNT papel de parede"),
                WS_CHILD | WS_VISIBLE | WS_DISABLED | WS_CLIPSIBLINGS,
                pt[0].x,
                pt[0].y,
                sw as i32,
                sh as i32,
                Some(parent),
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        let (w, h) = (buffer.0.clamp(1, sw.max(1)), buffer.1.clamp(1, sh.max(1)));
        let (mut dx, mut dy) = (96, 96);
        unsafe {
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        }
        let dpi = dx as f32 / 96.0;
        let made = (|| unsafe {
            let (swap, target) = gfx.chain(w, h, false)?;
            let back: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut rtv = None;
            gfx.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            // O fundo é ampliado pela composição até a tela inteira.
            let comp = gfx.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = gfx.dcomp.CreateVisual()?;
            let bg = gfx.dcomp.CreateVisual()?;
            bg.SetContent(&swap)?;
            let _ = bg.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR);
            let m = Matrix3x2 { m11: sw as f32 / w as f32, m12: 0.0, m21: 0.0, m22: sh as f32 / h as f32, m31: 0.0, m32: 0.0 };
            bg.SetTransform2(&m)?;
            root.AddVisual(&bg, false, None)?;
            let layer = if let Some(height) = widgets {
                // Canto direito, a partir de 11% da altura (o mesmo lugar dos widgets).
                let lw = ((360.0 + 48.0 + 16.0) * dpi).ceil();
                let lh = (height * dpi).ceil().min(sh as f32 - (sh as f32 * 0.11 - 8.0 * dpi).max(0.0)).max(1.0);
                let (x, y) = ((sw as f32 - lw).max(0.0).floor(), (sh as f32 * 0.11 - 8.0 * dpi).max(0.0).floor());
                let (lswap, ltarget) = gfx.chain(lw as u32, lh as u32, true)?;
                let v = gfx.dcomp.CreateVisual()?;
                v.SetContent(&lswap)?;
                v.SetOffsetX2(x)?;
                v.SetOffsetY2(y)?;
                root.AddVisual(&v, true, &bg)?;
                Some(Layer { swap: lswap, target: ltarget, _visual: v, x, y })
            } else {
                None
            };
            comp.SetRoot(&root)?;
            gfx.dcomp.Commit()?;
            windows_core::Result::Ok((swap, rtv.unwrap(), target, (comp, root), layer))
        })();
        let (swap, rtv, target, comp, layer) = match made {
            Ok(x) => x,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(e);
            }
        };
        let layer_bytes = layer.as_ref().map_or(0, |l| unsafe { l.swap.GetDesc1() }.map_or(0, |d| chain_bytes(d.Width, d.Height)));
        let bytes = chain_bytes(w, h) + layer_bytes;
        BYTES.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        Ok(Self { hwnd, rect, primary, dpi, swap, rtv, target, _comp: comp, layer, w, h, dirty: true, widgets_dirty: true, image: None, photo: None, bytes })
    }

    pub fn alive(&self) -> bool {
        unsafe { IsWindow(Some(self.hwnd)).as_bool() }
    }

    pub fn back(&self) -> Option<ID3D11Texture2D> {
        unsafe { self.swap.GetBuffer(0).ok() }
    }

    /// Cena animada: o shader pinta o buffer inteiro.
    pub fn scene(&self, gfx: &Gfx, scene: Scene, origin: (i32, i32), time: f32) {
        let k = 1.0 / 1000.0;
        let corner = [(self.rect.left - origin.0) as f32 * k, (self.rect.top - origin.1) as f32 * k];
        let span = [(self.rect.right - self.rect.left) as f32 * k, (self.rect.bottom - self.rect.top) as f32 * k];
        paint_scene(gfx, scene, &self.rtv, (self.w, self.h), corner, span, time);
    }

    /// Modo "papel de parede do Windows": desenha a mesma imagem, cortada para preencher.
    /// `span`: (canto e tamanho de todos os monitores juntos) no modo panorâmico.
    pub fn image(&mut self, gfx: &Gfx, path: Option<&std::path::Path>, fallback: [f32; 3], span: Option<((i32, i32), (i32, i32))>) {
        unsafe {
            if self.image.is_none() {
                if let Some(path) = path {
                    // Pedaço deste monitor dentro da imagem panorâmica (em pixels da tela).
                    let part = span.map(|(o, size)| (self.rect.left - o.0, self.rect.top - o.1, size.0, size.1, self.rect.right - self.rect.left, self.rect.bottom - self.rect.top));
                    self.image = load_image(gfx, path, self.w, self.h, part).map_err(|e| log::warn!("papel de parede: imagem não abriu: {e}")).ok();
                }
            }
            gfx.d2d.SetTarget(&self.target);
            gfx.d2d.BeginDraw();
            gfx.d2d.Clear(Some(&D2D1_COLOR_F { r: fallback[0], g: fallback[1], b: fallback[2], a: 1.0 }));
            if let Some(b) = &self.image {
                let s = b.GetSize();
                let dst = D2D_RECT_F {
                    left: (self.w as f32 - s.width) / 2.0,
                    top: (self.h as f32 - s.height) / 2.0,
                    right: (self.w as f32 + s.width) / 2.0,
                    bottom: (self.h as f32 + s.height) / 2.0,
                };
                gfx.d2d.DrawBitmap(b, Some(&dst), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
            }
            let _ = gfx.d2d.EndDraw(None, None);
        }
    }

    pub fn forget_image(&mut self) {
        self.image = None;
    }

    /// Widgets por cima (relógio, data, linhas do cartão e foto), no canto direito do principal.
    pub fn widgets(&mut self, gfx: &Gfx, lines: &Lines, card_on: bool) {
        // Foto: carrega só quando muda (do tamanho exato do cartão).
        let s = self.dpi;
        let (pw, ph) = ((360.0 * s).round() as u32, (PHOTO_H * s).round() as u32);
        match &lines.photo {
            Some(p) if self.photo.as_ref().is_none_or(|(q, _)| q != p) => {
                self.photo = match load_image(gfx, p, pw.max(1), ph.max(1), None) {
                    Ok(b) => Some((p.clone(), b)),
                    Err(e) => {
                        log::info!("widgets: foto não abriu ({e})");
                        None
                    }
                };
            }
            None => self.photo = None,
            _ => {}
        }
        let Some(layer) = &self.layer else { return };
        let s = self.dpi;
        let (sw, sh) = ((self.rect.right - self.rect.left) as f32, (self.rect.bottom - self.rect.top) as f32);
        let Some(big) = gfx.format(76.0 * s, DWRITE_FONT_WEIGHT_SEMI_LIGHT) else { return };
        let Some(mid) = gfx.format(19.0 * s, DWRITE_FONT_WEIGHT_NORMAL) else { return };
        let Some(small) = gfx.format(15.0 * s, DWRITE_FONT_WEIGHT_NORMAL) else { return };
        unsafe {
            let d = &gfx.d2d;
            d.SetTarget(&layer.target);
            d.BeginDraw();
            d.Clear(Some(&D2D1_COLOR_F::default()));
            // Desenha em coordenadas da tela; a camada começa em (x, y).
            d.SetTransform(&Matrix3x2 { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: -layer.x, m32: -layer.y });
            let Ok(brush) = d.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None) else {
                let _ = d.EndDraw(None, None);
                return;
            };
            let width = 360.0 * s;
            let right = sw - 48.0 * s;
            let left = right - width;
            let mut y = sh * 0.11;
            let text = |t: &str, f: &IDWriteTextFormat, height: f32, alpha: f32, y: f32| {
                let wide: Vec<u16> = t.encode_utf16().collect();
                let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);
                for (dx, a, c) in [(1.5 * s, 0.35 * alpha, 0.0), (0.0, alpha, 1.0)] {
                    brush.SetColor(&D2D1_COLOR_F { r: c, g: c, b: c, a });
                    let r = D2D_RECT_F { left: left + dx, top: y + dx, right: right + dx, bottom: y + height + dx };
                    d.DrawText(&wide, f, &r, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                }
            };
            if !lines.time.is_empty() {
                text(&lines.time, &big, 96.0 * s, 0.96, y);
                y += 92.0 * s;
            }
            if !lines.date.is_empty() {
                text(&lines.date, &mid, 28.0 * s, 0.88, y);
                y += 44.0 * s;
            }
            let rest: Vec<&String> = lines.rows.iter().collect();
            if !rest.is_empty() {
                let card = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left, top: y, right, bottom: y + (14.0 + 26.0 * rest.len() as f32) * s },
                    radiusX: 16.0 * s,
                    radiusY: 16.0 * s,
                };
                if card_on {
                    brush.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.26 });
                    d.FillRoundedRectangle(&card, &brush);
                    brush.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.14 });
                    d.DrawRoundedRectangle(&card, &brush, 1.0, None);
                }
                let inner_right = right - 16.0 * s;
                let mut ly = y + 9.0 * s;
                for line in rest {
                    let wide: Vec<u16> = vitral_core::i18n::tr(line).encode_utf16().collect();
                    let _ = small.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_TRAILING);
                    brush.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.9 });
                    let r = D2D_RECT_F { left: left + 16.0 * s, top: ly, right: inner_right, bottom: ly + 22.0 * s };
                    d.DrawText(&wide, &small, &r, &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    ly += 26.0 * s;
                }
                y = card.rect.bottom + 12.0 * s;
            }
            if let Some((_, bmp)) = &self.photo {
                let r = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left, top: y, right, bottom: y + PHOTO_H * s }, radiusX: 16.0 * s, radiusY: 16.0 * s };
                if let Ok(b) = d.CreateBitmapBrush(bmp, None, None) {
                    b.SetTransform(&Matrix3x2 { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: left, m32: y });
                    d.FillRoundedRectangle(&r, &b);
                    brush.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.18 });
                    d.DrawRoundedRectangle(&r, &brush, 1.0, None);
                }
            }
            d.SetTransform(&Matrix3x2::identity());
            let _ = d.EndDraw(None, None);
        }
    }

    pub fn present(&self) {
        unsafe {
            let _ = self.swap.Present(0, DXGI_PRESENT(0));
        }
    }

    /// Só a camada dos widgets mudou (o relógio virou o minuto, por exemplo).
    pub fn present_widgets(&self) {
        if let Some(l) = &self.layer {
            unsafe {
                let _ = l.swap.Present(0, DXGI_PRESENT(0));
            }
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        BYTES.fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Altura da foto do widget de foto (DIP).
pub const PHOTO_H: f32 = 220.0;

/// Textos dos widgets (vazio = não mostrar).
#[derive(Clone, Default, PartialEq)]
pub struct Lines {
    pub time: String,
    pub date: String,
    /// Último uso de CPU e memória lido (guardado entre leituras).
    pub system: Option<String>,
    /// Linhas do cartão, já na ordem.
    pub rows: Vec<String>,
    pub photo: Option<std::path::PathBuf>,
}

/// `part`: (x, y, largura total, altura total, largura do monitor, altura do monitor) no panorâmico.
fn load_image(gfx: &Gfx, path: &std::path::Path, w: u32, h: u32, part: Option<(i32, i32, i32, i32, i32, i32)>) -> windows_core::Result<ID2D1Bitmap1> {
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = wic.CreateDecoderFromFilename(&HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut iw, mut ih) = (0u32, 0u32);
        frame.GetSize(&mut iw, &mut ih)?;
        // Escala para cobrir a tela inteira (o excesso fica de fora, centralizado). No panorâmico,
        // a área coberta é a de todos os monitores, e este monitor pega só o pedaço dele.
        let (cover_w, cover_h, off) = match part {
            Some((x, y, tw, th, mw, mh)) if mw > 0 && mh > 0 => {
                let (kx, ky) = (w as f32 / mw as f32, h as f32 / mh as f32);
                ((tw as f32 * kx).ceil() as u32, (th as f32 * ky).ceil() as u32, Some(((x as f32 * kx) as u32, (y as f32 * ky) as u32)))
            }
            _ => (w, h, None),
        };
        let k = (cover_w as f32 / iw.max(1) as f32).max(cover_h as f32 / ih.max(1) as f32);
        let (sw, sh) = (((iw as f32 * k).ceil() as u32).max(cover_w), ((ih as f32 * k).ceil() as u32).max(cover_h));
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&frame, sw, sh, WICBitmapInterpolationModeHighQualityCubic)?;
        // Só a parte visível vai para a placa de vídeo.
        let clip = wic.CreateBitmapClipper()?;
        let (cx, cy) = ((sw - cover_w) / 2, (sh - cover_h) / 2);
        let (ox, oy) = off.unwrap_or((0, 0));
        let (x, y) = ((cx + ox).min(sw - w), (cy + oy).min(sh - h));
        let rect = WICRect { X: x as i32, Y: y as i32, Width: w as i32, Height: h as i32 };
        clip.Initialize(&scaler, &rect)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&clip, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        gfx.d2d.CreateBitmapFromWicBitmap(&conv, Some(&props))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Desenha cada cena fora da tela e grava em BMP, para olhar o resultado:
    /// `cargo test --release -p vitral-desktop -- --ignored` com VITRAL_CENAS=pasta.
    #[test]
    #[ignore]
    fn draw_scenes_to_files() {
        let dir = std::path::PathBuf::from(std::env::var("VITRAL_CENAS").expect("VITRAL_CENAS"));
        let gfx = Gfx::new().unwrap();
        let (w, h) = (960u32, 540u32);
        for scene in Scene::ALL {
            for (n, time) in [(0, 0.4f32), (1, 40.0)] {
                unsafe {
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: w,
                        Height: h,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                        ..Default::default()
                    };
                    let mut tex = None;
                    gfx.device.CreateTexture2D(&desc, None, Some(&mut tex)).unwrap();
                    let tex = tex.unwrap();
                    let mut rtv = None;
                    gfx.device.CreateRenderTargetView(&tex, None, Some(&mut rtv)).unwrap();
                    let started = std::time::Instant::now();
                    paint_scene(&gfx, scene, &rtv.unwrap(), (w, h), [0.0, 0.0], [1.92, 1.08], time);
                    let read = D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..desc };
                    let mut copy = None;
                    gfx.device.CreateTexture2D(&read, None, Some(&mut copy)).unwrap();
                    let copy = copy.unwrap();
                    gfx.ctx.CopyResource(&copy, &tex);
                    let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                    gfx.ctx.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
                    println!("{scene:?}: {:.1} ms", started.elapsed().as_secs_f32() * 1000.0);
                    let mut out = Vec::new();
                    out.extend_from_slice(b"BM");
                    out.extend_from_slice(&(54 + w * h * 4).to_le_bytes());
                    out.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0]);
                    out.extend_from_slice(&w.to_le_bytes());
                    out.extend_from_slice(&(-(h as i32)).to_le_bytes());
                    out.extend_from_slice(&[1, 0, 32, 0]);
                    out.extend_from_slice(&[0; 24]);
                    for y in 0..h {
                        out.extend_from_slice(std::slice::from_raw_parts((map.pData as *const u8).add((y * map.RowPitch) as usize), w as usize * 4));
                    }
                    gfx.ctx.Unmap(&copy, 0);
                    std::fs::write(dir.join(format!("{}-{n}.bmp", scene.info().0)), out).unwrap();
                }
            }
        }
    }
}
