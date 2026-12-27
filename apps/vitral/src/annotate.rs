//! Anotar uma captura ("anotar" na busca, ou E numa captura fixada): setas, caixas, marca-texto,
//! desfoque (pixels grandes), tarja preta para esconder dados e números.
//! Teclas: 1–6 trocam a ferramenta, C troca a cor, Ctrl+Z desfaz, Ctrl+C copia, Ctrl+S salva em
//! Imagens › Vitral, Esc fecha. O botão "Arrastar" leva o resultado para dentro de outro app.
//! Uma janela por vez, GDI puro; ao fechar, a memória volta toda.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTAnnotate");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Arrow,
    Box,
    Marker,
    Blur,
    Redact,
    Number,
}

const TOOLS: [(Tool, &str); 6] = [
    (Tool::Arrow, "Seta"),
    (Tool::Box, "Caixa"),
    (Tool::Marker, "Marca-texto"),
    (Tool::Blur, "Desfocar"),
    (Tool::Redact, "Tarja"),
    (Tool::Number, "Número"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Btn {
    Tool(Tool),
    Color,
    Undo,
    Copy,
    Save,
    Drag,
}

/// Vermelho, amarelo, verde, azul, preto (COLORREF = 0x00BBGGRR).
const COLORS: [u32; 5] = [0x002D2DE8, 0x0000D2FF, 0x005AB428, 0x00F07828, 0x00202020];

#[derive(Clone, Copy)]
struct Shape {
    tool: Tool,
    a: POINT,
    b: POINT,
    color: u32,
    n: u32,
}

struct Editor {
    hwnd: HWND,
    w: i32,
    h: i32,
    base: Vec<u8>,
    shapes: Vec<Shape>,
    tool: Tool,
    color: usize,
    drag: Option<Shape>,
    dc: HDC,
    canvas: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    view: RECT,
    k: f32,
    buttons: Vec<(RECT, Btn)>,
    status: String,
}

thread_local! {
    static ED: RefCell<Option<Editor>> = const { RefCell::new(None) };
}

/// Abre o editor com a imagem (qualquer formato que o Windows lê).
pub fn open(path: &Path) -> bool {
    let Ok((w, h, base)) = vitral_convert::load_image(path) else { return false };
    let (w, h) = (w as i32, h as i32);
    if let Some(old) = ED.with(|e| e.borrow().as_ref().map(|e| e.hwnd)) {
        unsafe {
            let _ = DestroyWindow(old);
        }
    }
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let screen = GetDC(None);
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(None, screen);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(canvas) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return false;
        };
        let old = SelectObject(dc, canvas.into());
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let work = crate::sys::monitor_info(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST)).rcWork;
        let (ww, wh) = (work.right - work.left, work.bottom - work.top);
        let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as i32;
        let bar = 46 * dpi / 96;
        let k = (ww as f32 * 0.8 / w as f32).min((wh as f32 * 0.8 - bar as f32) / h as f32).min(1.0);
        let cw = ((w as f32 * k) as i32).max(900 * dpi / 96).min(ww);
        let ch = ((h as f32 * k) as i32 + bar).max(300 * dpi / 96).min(wh);
        let mut r = RECT { left: 0, top: 0, right: cw, bottom: ch };
        let _ = AdjustWindowRectEx(&mut r, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0));
        let (fw, fh) = ((r.right - r.left).min(ww), (r.bottom - r.top).min(wh));
        let title = format!("{} — VitralNT", vitral_core::i18n::tr("Anotar captura"));
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            &windows::core::HSTRING::from(title),
            WS_OVERLAPPEDWINDOW,
            work.left + (ww - fw) / 2,
            work.top + (wh - fh) / 2,
            fw,
            fh,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            SelectObject(dc, old);
            let _ = DeleteObject(canvas.into());
            let _ = DeleteDC(dc);
            return false;
        };
        ED.with(|e| {
            *e.borrow_mut() = Some(Editor {
                hwnd,
                w,
                h,
                base,
                shapes: Vec::new(),
                tool: Tool::Arrow,
                color: 0,
                drag: None,
                dc,
                canvas,
                old,
                bits: bits as *mut u8,
                view: RECT::default(),
                k: 1.0,
                buttons: Vec::new(),
                status: String::new(),
            })
        });
        compose();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    true
}

/// Abre e já copia (para a captura recém-tirada ir direto para a área de transferência).
pub fn open_and_copy(path: &Path) {
    if open(path) {
        if let Some(h) = ED.with(|e| e.borrow().as_ref().map(|e| e.hwnd)) {
            press(h, Btn::Copy);
        }
    }
}

fn thickness(w: i32, h: i32) -> i32 {
    (w.max(h) / 350).max(3)
}

fn rect_of(a: POINT, b: POINT, w: i32, h: i32) -> RECT {
    RECT { left: a.x.min(b.x).clamp(0, w), top: a.y.min(b.y).clamp(0, h), right: a.x.max(b.x).clamp(0, w), bottom: a.y.max(b.y).clamp(0, h) }
}

/// Redesenha a imagem com todas as marcas, na ordem em que foram feitas.
fn compose() {
    ED.with(|e| {
        let e = e.borrow();
        let Some(e) = e.as_ref() else { return };
        let len = (e.w * e.h * 4) as usize;
        unsafe {
            let _ = GdiFlush();
            let px = std::slice::from_raw_parts_mut(e.bits, len);
            px.copy_from_slice(&e.base[..len]);
            for s in e.shapes.iter().chain(e.drag.iter()) {
                apply(e, px, s);
            }
            let _ = GdiFlush();
            for a in px.chunks_exact_mut(4) {
                a[3] = 255;
            }
            let _ = InvalidateRect(Some(e.hwnd), None, false);
        }
    });
}

fn apply(e: &Editor, px: &mut [u8], s: &Shape) {
    let (w, h) = (e.w, e.h);
    let t = thickness(w, h);
    let rgb = |c: u32| ((c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8);
    unsafe {
        match s.tool {
            Tool::Blur | Tool::Redact | Tool::Marker => {
                let _ = GdiFlush();
                let r = rect_of(s.a, s.b, w, h);
                if r.right <= r.left || r.bottom <= r.top {
                    return;
                }
                let idx = |x: i32, y: i32| ((y * w + x) * 4) as usize;
                match s.tool {
                    Tool::Redact => {
                        for y in r.top..r.bottom {
                            for x in r.left..r.right {
                                let i = idx(x, y);
                                px[i..i + 3].copy_from_slice(&[16, 16, 16]);
                            }
                        }
                    }
                    Tool::Marker => {
                        // Como marca-texto de verdade: multiplica, o texto continua legível.
                        let (r0, g0, b0) = rgb(s.color);
                        for y in r.top..r.bottom {
                            for x in r.left..r.right {
                                let i = idx(x, y);
                                px[i] = (px[i] as u32 * b0 as u32 / 255) as u8;
                                px[i + 1] = (px[i + 1] as u32 * g0 as u32 / 255) as u8;
                                px[i + 2] = (px[i + 2] as u32 * r0 as u32 / 255) as u8;
                            }
                        }
                    }
                    _ => {
                        // Desfoque em blocos: some com o texto sem deixar dá para ler.
                        let block = (w.max(h) / 110).max(10);
                        let mut by = r.top;
                        while by < r.bottom {
                            let mut bx = r.left;
                            let y1 = (by + block).min(r.bottom);
                            while bx < r.right {
                                let x1 = (bx + block).min(r.right);
                                let mut sum = [0u32; 3];
                                let mut n = 0u32;
                                for y in by..y1 {
                                    for x in bx..x1 {
                                        let i = idx(x, y);
                                        sum[0] += px[i] as u32;
                                        sum[1] += px[i + 1] as u32;
                                        sum[2] += px[i + 2] as u32;
                                        n += 1;
                                    }
                                }
                                let avg = [(sum[0] / n.max(1)) as u8, (sum[1] / n.max(1)) as u8, (sum[2] / n.max(1)) as u8];
                                for y in by..y1 {
                                    for x in bx..x1 {
                                        let i = idx(x, y);
                                        px[i..i + 3].copy_from_slice(&avg);
                                    }
                                }
                                bx = x1;
                            }
                            by = y1;
                        }
                    }
                }
            }
            Tool::Box => {
                let pen = CreatePen(PS_SOLID, t, COLORREF(s.color));
                let oldp = SelectObject(e.dc, pen.into());
                let oldb = SelectObject(e.dc, GetStockObject(NULL_BRUSH));
                let _ = Rectangle(e.dc, s.a.x.min(s.b.x), s.a.y.min(s.b.y), s.a.x.max(s.b.x), s.a.y.max(s.b.y));
                SelectObject(e.dc, oldp);
                SelectObject(e.dc, oldb);
                let _ = DeleteObject(pen.into());
            }
            Tool::Arrow => {
                let (dx, dy) = ((s.b.x - s.a.x) as f32, (s.b.y - s.a.y) as f32);
                let len = (dx * dx + dy * dy).sqrt();
                if len < 2.0 {
                    return;
                }
                let (ux, uy) = (dx / len, dy / len);
                let head = (t as f32 * 4.0 + 10.0).min(len);
                let half = head * 0.55;
                let base = (s.b.x as f32 - ux * head, s.b.y as f32 - uy * head);
                let pen = CreatePen(PS_SOLID, t, COLORREF(s.color));
                let brush = CreateSolidBrush(COLORREF(s.color));
                let oldp = SelectObject(e.dc, pen.into());
                let oldb = SelectObject(e.dc, brush.into());
                let _ = MoveToEx(e.dc, s.a.x, s.a.y, None);
                let _ = LineTo(e.dc, base.0 as i32, base.1 as i32);
                let thin = CreatePen(PS_SOLID, 1, COLORREF(s.color));
                SelectObject(e.dc, thin.into());
                let tri = [
                    s.b,
                    POINT { x: (base.0 - uy * half) as i32, y: (base.1 + ux * half) as i32 },
                    POINT { x: (base.0 + uy * half) as i32, y: (base.1 - ux * half) as i32 },
                ];
                let _ = Polygon(e.dc, &tri);
                SelectObject(e.dc, oldp);
                SelectObject(e.dc, oldb);
                let _ = DeleteObject(pen.into());
                let _ = DeleteObject(thin.into());
                let _ = DeleteObject(brush.into());
            }
            Tool::Number => {
                let r = t * 3 + 8;
                let brush = CreateSolidBrush(COLORREF(s.color));
                let oldb = SelectObject(e.dc, brush.into());
                let oldp = SelectObject(e.dc, GetStockObject(NULL_PEN));
                let _ = Ellipse(e.dc, s.a.x - r, s.a.y - r, s.a.x + r, s.a.y + r);
                let font = CreateFontW(-(r * 13 / 10), 0, 0, 0, 700, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"));
                let oldf = SelectObject(e.dc, font.into());
                SetBkMode(e.dc, TRANSPARENT);
                let dark = s.color == COLORS[1];
                SetTextColor(e.dc, COLORREF(if dark { 0x00202020 } else { 0x00FFFFFF }));
                let mut text: Vec<u16> = s.n.to_string().encode_utf16().collect();
                let mut rc = RECT { left: s.a.x - r, top: s.a.y - r, right: s.a.x + r, bottom: s.a.y + r };
                DrawTextW(e.dc, &mut text, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                SelectObject(e.dc, oldf);
                SelectObject(e.dc, oldb);
                SelectObject(e.dc, oldp);
                let _ = DeleteObject(font.into());
                let _ = DeleteObject(brush.into());
            }
        }
    }
}

fn dpi(hwnd: HWND) -> i32 {
    unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32 }
}

fn label(b: Btn) -> String {
    use vitral_core::i18n::tr;
    match b {
        Btn::Tool(t) => tr(TOOLS.iter().find(|x| x.0 == t).map(|x| x.1).unwrap_or("")).into_owned(),
        Btn::Color => tr("Cor").into_owned(),
        Btn::Undo => tr("Desfazer").into_owned(),
        Btn::Copy => tr("Copiar").into_owned(),
        Btn::Save => tr("Salvar").into_owned(),
        Btn::Drag => tr("Arrastar").into_owned(),
    }
}

fn paint(hwnd: HWND) {
    ED.with(|e| {
        let mut e = e.borrow_mut();
        let Some(e) = e.as_mut() else { return };
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let mem = CreateCompatibleDC(Some(hdc));
            let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
            let oldbmp = SelectObject(mem, bmp.into());
            let d = dpi(hwnd);
            let bar = 46 * d / 96;
            let bg = CreateSolidBrush(COLORREF(0x00221E1C));
            FillRect(mem, &rc, bg);
            let _ = DeleteObject(bg.into());
            // Imagem cabendo embaixo da barra, centralizada.
            let (aw, ah) = ((rc.right - 16).max(1), (rc.bottom - bar - 8).max(1));
            let k = (aw as f32 / e.w as f32).min(ah as f32 / e.h as f32).min(1.0);
            let (vw, vh) = ((e.w as f32 * k) as i32, (e.h as f32 * k) as i32);
            let vx = (rc.right - vw) / 2;
            let vy = bar + (rc.bottom - bar - vh) / 2;
            e.view = RECT { left: vx, top: vy, right: vx + vw, bottom: vy + vh };
            e.k = k;
            SetStretchBltMode(mem, HALFTONE);
            let _ = StretchBlt(mem, vx, vy, vw, vh, Some(e.dc), 0, 0, e.w, e.h, SRCCOPY);
            // Barra de botões.
            let font = CreateFontW(-(14 * d / 96), 0, 0, 0, 500, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
            let oldf = SelectObject(mem, font.into());
            SetBkMode(mem, TRANSPARENT);
            let mut x = 8 * d / 96;
            let pad = 12 * d / 96;
            let (top, bottom) = (7 * d / 96, bar - 7 * d / 96);
            e.buttons.clear();
            let mut list: Vec<Btn> = TOOLS.iter().map(|t| Btn::Tool(t.0)).collect();
            list.extend([Btn::Color, Btn::Undo, Btn::Copy, Btn::Save, Btn::Drag]);
            for b in list {
                let text = label(b);
                let wide: Vec<u16> = text.encode_utf16().collect();
                let mut sz = SIZE::default();
                let _ = GetTextExtentPoint32W(mem, &wide, &mut sz);
                let swatch = if b == Btn::Color { 18 * d / 96 } else { 0 };
                let r = RECT { left: x, top, right: x + sz.cx + pad * 2 + swatch, bottom };
                if matches!(b, Btn::Color | Btn::Undo) {
                    x += 10 * d / 96;
                }
                let r = RECT { left: x, right: x + (r.right - r.left), ..r };
                let on = b == Btn::Tool(e.tool);
                let fill = CreateSolidBrush(COLORREF(if on { 0x00B07030 } else { 0x00403835 }));
                let oldb = SelectObject(mem, fill.into());
                let oldp = SelectObject(mem, GetStockObject(NULL_PEN));
                let _ = RoundRect(mem, r.left, r.top, r.right, r.bottom, 10 * d / 96, 10 * d / 96);
                SelectObject(mem, oldb);
                let _ = DeleteObject(fill.into());
                if b == Btn::Color {
                    let c = CreateSolidBrush(COLORREF(COLORS[e.color]));
                    SelectObject(mem, c.into());
                    let cy = (r.top + r.bottom) / 2;
                    let s = 6 * d / 96;
                    let _ = Ellipse(mem, r.left + pad - 2, cy - s, r.left + pad - 2 + s * 2, cy + s);
                    SelectObject(mem, oldb);
                    let _ = DeleteObject(c.into());
                }
                SelectObject(mem, oldp);
                SetTextColor(mem, COLORREF(0x00F0F0F0));
                let mut tr = RECT { left: r.left + swatch, ..r };
                let mut wide = wide;
                DrawTextW(mem, &mut wide, &mut tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                e.buttons.push((r, b));
                x = r.right + 6 * d / 96;
            }
            if !e.status.is_empty() {
                SetTextColor(mem, COLORREF(0x0080E0A0));
                let mut wide: Vec<u16> = e.status.encode_utf16().collect();
                let mut tr = RECT { left: x + 8 * d / 96, top: 0, right: rc.right - 10 * d / 96, bottom: bar };
                DrawTextW(mem, &mut wide, &mut tr, DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
            }
            SelectObject(mem, oldf);
            let _ = DeleteObject(font.into());
            let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
            SelectObject(mem, oldbmp);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            let _ = EndPaint(hwnd, &ps);
        }
    });
}

/// Ponto da janela → ponto da imagem.
fn to_image(e: &Editor, x: i32, y: i32) -> POINT {
    let k = e.k.max(0.01);
    POINT { x: (((x - e.view.left) as f32) / k) as i32, y: (((y - e.view.top) as f32) / k) as i32 }
}

fn result_pixels() -> Option<(i32, i32, Vec<u8>)> {
    ED.with(|e| {
        let e = e.borrow();
        let e = e.as_ref()?;
        unsafe {
            let _ = GdiFlush();
            Some((e.w, e.h, std::slice::from_raw_parts(e.bits, (e.w * e.h * 4) as usize).to_vec()))
        }
    })
}

fn pictures_dir() -> PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Pictures, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let base = unsafe { SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None) }
        .ok()
        .and_then(|p| unsafe {
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            s
        })
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("VitralNT")
}

fn write_png(dir: &Path) -> Option<PathBuf> {
    let (w, h, px) = result_pixels()?;
    let _ = std::fs::create_dir_all(dir);
    let out = dir.join(format!("{} {}.png", vitral_core::i18n::tr("Captura anotada"), crate::recorder::stamp()));
    vitral_convert::save_png(&out, w as u32, h as u32, px).ok()?;
    Some(out)
}

fn set_status(s: String) {
    ED.with(|e| {
        if let Some(e) = e.borrow_mut().as_mut() {
            e.status = s;
            unsafe {
                let _ = InvalidateRect(Some(e.hwnd), None, false);
            }
        }
    });
}

/// Copia como imagem (DIB para todos os apps e PNG para os que preferem).
fn copy(hwnd: HWND) -> bool {
    let Some((w, h, px)) = result_pixels() else { return false };
    let png = write_png(&std::env::temp_dir().join("VitralNT")).and_then(|p| {
        let b = std::fs::read(&p).ok();
        let _ = std::fs::remove_file(&p);
        b
    });
    let mut dib = Vec::with_capacity(40 + px.len());
    let header = BITMAPINFOHEADER {
        biSize: 40,
        biWidth: w,
        biHeight: h,
        biPlanes: 1,
        biBitCount: 32,
        biSizeImage: (w * h * 4) as u32,
        ..Default::default()
    };
    dib.extend_from_slice(unsafe { std::slice::from_raw_parts(&header as *const _ as *const u8, 40) });
    for row in px.chunks_exact((w * 4) as usize).rev() {
        dib.extend_from_slice(row);
    }
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    unsafe {
        let put = |fmt: u32, data: &[u8]| -> bool {
            let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { return false };
            let p = GlobalLock(g) as *mut u8;
            if p.is_null() {
                return false;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(g);
            SetClipboardData(fmt, Some(windows::Win32::Foundation::HANDLE(g.0))).is_ok()
        };
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = put(8 /* CF_DIB */, &dib);
        if let Some(png) = png {
            let _ = put(RegisterClipboardFormatW(w!("PNG")), &png);
        }
        let _ = CloseClipboard();
        ok
    }
}

fn press(hwnd: HWND, b: Btn) {
    use vitral_core::i18n::tr;
    match b {
        Btn::Tool(t) => ED.with(|e| {
            if let Some(e) = e.borrow_mut().as_mut() {
                e.tool = t;
            }
        }),
        Btn::Color => ED.with(|e| {
            if let Some(e) = e.borrow_mut().as_mut() {
                e.color = (e.color + 1) % COLORS.len();
            }
        }),
        Btn::Undo => {
            ED.with(|e| {
                if let Some(e) = e.borrow_mut().as_mut() {
                    e.shapes.pop();
                }
            });
            compose();
        }
        Btn::Copy => set_status(if copy(hwnd) { tr("Copiado ✓").into_owned() } else { tr("Não deu para copiar").into_owned() }),
        Btn::Save => match write_png(&pictures_dir()) {
            Some(_) => set_status(tr("Salvo em Imagens › VitralNT ✓").into_owned()),
            None => set_status(tr("Não deu para salvar").into_owned()),
        },
        Btn::Drag => {
            if let Some(p) = write_png(&std::env::temp_dir().join("VitralNT").join("arrastar")) {
                if crate::dragout::drag_file(&p) {
                    set_status(tr("Enviado ✓").into_owned());
                }
            }
        }
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let pt = || POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
        match msg {
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_SIZE => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let p = pt();
                if let Some(b) = ED.with(|e| e.borrow().as_ref().and_then(|e| e.buttons.iter().find(|(r, _)| p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom).map(|x| x.1))) {
                    press(hwnd, b);
                    return LRESULT(0);
                }
                let started = ED.with(|e| {
                    let mut e = e.borrow_mut();
                    let e = e.as_mut()?;
                    let ip = to_image(e, p.x, p.y);
                    if ip.x < 0 || ip.y < 0 || ip.x > e.w || ip.y > e.h {
                        return None;
                    }
                    let color = COLORS[e.color];
                    if e.tool == Tool::Number {
                        let n = e.shapes.iter().filter(|s| s.tool == Tool::Number).count() as u32 + 1;
                        e.shapes.push(Shape { tool: Tool::Number, a: ip, b: ip, color, n });
                        Some(false)
                    } else {
                        // Marca-texto sempre começa amarelo (a cor que lembra caneta).
                        let color = if e.tool == Tool::Marker && e.color == 0 { COLORS[1] } else { color };
                        e.drag = Some(Shape { tool: e.tool, a: ip, b: ip, color, n: 0 });
                        Some(true)
                    }
                });
                match started {
                    Some(true) => {
                        SetCapture(hwnd);
                    }
                    Some(false) => compose(),
                    None => {}
                }
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                let p = pt();
                let moving = ED.with(|e| {
                    let mut e = e.borrow_mut();
                    let e = e.as_mut()?;
                    let ip = to_image(e, p.x, p.y);
                    e.drag.as_mut().map(|d| d.b = ip)
                });
                if moving.is_some() {
                    compose();
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let _ = ReleaseCapture();
                ED.with(|e| {
                    if let Some(e) = e.borrow_mut().as_mut() {
                        if let Some(d) = e.drag.take() {
                            if (d.a.x - d.b.x).abs() + (d.a.y - d.b.y).abs() > 4 {
                                e.shapes.push(d);
                            }
                        }
                    }
                });
                compose();
                LRESULT(0)
            }
            WM_KEYDOWN => {
                let ctrl = GetKeyState(0x11) < 0;
                let b = match wp.0 {
                    0x31..=0x36 if !ctrl => Some(Btn::Tool(TOOLS[wp.0 - 0x31].0)),
                    0x43 if ctrl => Some(Btn::Copy),
                    0x43 => Some(Btn::Color),
                    0x5A if ctrl => Some(Btn::Undo),
                    0x53 if ctrl => Some(Btn::Save),
                    0x1B => {
                        let _ = DestroyWindow(hwnd);
                        None
                    }
                    _ => None,
                };
                if let Some(b) = b {
                    press(hwnd, b);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                if let Some(e) = ED.with(|e| e.borrow_mut().take()) {
                    SelectObject(e.dc, e.old);
                    let _ = DeleteObject(e.canvas.into());
                    let _ = DeleteDC(e.dc);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
