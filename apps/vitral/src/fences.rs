//! Grupos na área de trabalho: painéis translúcidos com título, atrás dos ícones, um por grupo
//! ("Pastas", "Imagens"...). São só o fundo: os arquivos continuam nas pastas deles.
//!
//! Cada painel é uma janelinha filha da WorkerW do Explorer (a mesma camada do papel de parede),
//! com transparência por pixel. Gasta só o tamanho do painel (≈ largura × altura × 4 bytes)
//! e nada quando não há grupos. Os grupos ficam em `area_de_trabalho\grupos.txt`.

use std::cell::RefCell;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTGrupo");

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    /// Coordenadas de tela.
    pub rect: RECT,
    pub title: String,
}

thread_local! {
    static WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

fn file() -> std::path::PathBuf {
    vitral_core::paths::data_dir().join("area_de_trabalho").join("grupos.txt")
}

pub fn to_text(groups: &[Group]) -> String {
    groups.iter().map(|g| format!("{}\t{}\t{}\t{}\t{}\n", g.rect.left, g.rect.top, g.rect.right, g.rect.bottom, g.title)).collect()
}

pub fn from_text(t: &str) -> Vec<Group> {
    t.lines()
        .filter_map(|l| {
            let v: Vec<&str> = l.splitn(5, '\t').collect();
            if v.len() < 5 {
                return None;
            }
            let n = |i: usize| v[i].parse::<i32>().ok();
            Some(Group { rect: RECT { left: n(0)?, top: n(1)?, right: n(2)?, bottom: n(3)? }, title: v[4].to_string() })
        })
        .collect()
}

pub fn load() -> Vec<Group> {
    std::fs::read_to_string(file()).map(|t| from_text(&t)).unwrap_or_default()
}

pub fn save(groups: &[Group]) {
    let f = file();
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if groups.is_empty() {
        let _ = std::fs::remove_file(f);
    } else {
        let _ = vitral_core::safefile::write(&f, to_text(groups));
    }
}

unsafe extern "system" fn proc(h: HWND, m: u32, w: windows::Win32::Foundation::WPARAM, l: windows::Win32::Foundation::LPARAM) -> windows::Win32::Foundation::LRESULT {
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// Tira todos os painéis da tela.
pub fn hide() {
    WINDOWS.with(|w| {
        for h in w.borrow_mut().drain(..) {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    });
}

/// Mostra os grupos (troca os que já estavam). `dark`: painel escuro (tema escuro) ou claro.
pub fn show(groups: &[Group], dark: bool) {
    hide();
    if groups.is_empty() {
        return;
    }
    let Some(host) = vitral_desktop::worker() else {
        log::warn!("grupos: não achei a camada atrás dos ícones");
        return;
    };
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: CLASS, ..Default::default() });
        for g in groups {
            let (w, h) = (g.rect.right - g.rect.left, g.rect.bottom - g.rect.top);
            if w < 16 || h < 16 {
                continue;
            }
            // Da tela para as coordenadas da WorkerW.
            let mut p = [POINT { x: g.rect.left, y: g.rect.top }];
            MapWindowPoints(None, Some(host), &mut p);
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
                CLASS,
                w!(""),
                WS_CHILD | WS_VISIBLE,
                p[0].x,
                p[0].y,
                w,
                h,
                Some(host),
                None,
                Some(module.into()),
                None,
            ) else {
                continue;
            };
            let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            paint(hwnd, w, h, &vitral_core::i18n::tr(&g.title), dark, scale);
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            WINDOWS.with(|v| v.borrow_mut().push(hwnd));
        }
    }
    log::info!("grupos: {} painel(is) na área de trabalho", groups.len());
}

/// Desenha o painel num bitmap com transparência por pixel e entrega ao Windows.
fn paint(hwnd: HWND, w: i32, h: i32, title: &str, dark: bool, scale: f32) {
    unsafe {
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            return;
        };
        let old = SelectObject(mem, dib.into());
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);

        // Título: texto branco sobre preto, sem ClearType; o cinza vira a cobertura (alfa).
        let title_h = (28.0 * scale) as i32;
        let font = CreateFontW(-((13.0 * scale) as i32), 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY, 0, w!("Segoe UI"));
        let of = SelectObject(mem, font.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(0x00ff_ffff));
        let mut buf: Vec<u16> = title.encode_utf16().collect();
        let mut r = RECT { left: (12.0 * scale) as i32, top: 0, right: w - (8.0 * scale) as i32, bottom: title_h };
        DrawTextW(mem, &mut buf, &mut r, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(mem, of);
        let _ = DeleteObject(font.into());
        let text: Vec<u8> = px.iter().map(|p| ((p >> 8) & 0xff) as u8).collect();

        // Painel: cantos arredondados, fundo translúcido, faixa do título um pouco mais forte, borda fina.
        let (base, edge, band): (u32, f32, f32) = if dark { (0x10_14_1c, 0.34, 0.46) } else { (0xf4_f6_fa, 0.30, 0.42) };
        let radius = 12.0 * scale;
        let (wf, hf) = (w as f32, h as f32);
        for y in 0..h {
            for x in 0..w {
                // Distância até a borda do retângulo arredondado (negativa = dentro).
                let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                let dx = (radius - cx).max(cx - (wf - radius)).max(0.0);
                let dy = (radius - cy).max(cy - (hf - radius)).max(0.0);
                let d = (dx * dx + dy * dy).sqrt() - radius;
                let cover = (0.5 - d).clamp(0.0, 1.0);
                let border = if d > -1.5 * scale { 0.25 } else { 0.0 };
                let mut a = if (y as i32) < title_h { band } else { edge } * cover;
                let (mut rr, mut gg, mut bb) = (((base >> 16) & 0xff) as f32, ((base >> 8) & 0xff) as f32, (base & 0xff) as f32);
                if border > 0.0 {
                    let wc = if dark { 255.0 } else { 0.0 };
                    rr = rr * (1.0 - border) + wc * border;
                    gg = gg * (1.0 - border) + wc * border;
                    bb = bb * (1.0 - border) + wc * border;
                    a = (a + border * cover * 0.6).min(1.0);
                }
                // Texto por cima.
                let t = text[(y * w + x) as usize] as f32 / 255.0 * cover;
                let tc = if dark { 255.0 } else { 20.0 };
                let out_a = t + a * (1.0 - t);
                let mix = |c: f32| (tc * t + c * a * (1.0 - t)).clamp(0.0, 255.0) as u32; // pré-multiplicado
                px[(y * w + x) as usize] = ((out_a * 255.0) as u32) << 24 | mix(rr) << 16 | mix(gg) << 8 | mix(bb);
            }
        }

        let size = SIZE { cx: w, cy: h };
        let src = POINT::default();
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, ..Default::default() };
        let _ = UpdateLayeredWindow(hwnd, Some(screen), None, Some(&size), Some(mem), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA);
        SelectObject(mem, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_round_trip() {
        let g = vec![Group { rect: RECT { left: -1080, top: 10, right: -800, bottom: 500 }, title: "Imagens".into() }];
        assert_eq!(from_text(&to_text(&g)), g);
    }
}
