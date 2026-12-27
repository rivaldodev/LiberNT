//! Grupos virtuais: painéis na área de trabalho com atalhos para o que NÃO está na área de
//! trabalho (programas, pastas, arquivos de qualquer lugar). Arraste arquivos ou pastas para
//! dentro para incluir; clique abre; botão direito tira do grupo ou apaga o grupo.
//! O painel fica no fundo, junto da área de trabalho (não some com Windows + D), e dá para
//! arrastar pelo título e mudar o tamanho pelas bordas. Nada é copiado: só o caminho é guardado
//! em `area_de_trabalho\grupos_virtuais.txt`. Sem grupos, não existe janela nenhuma.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTGrupoVirtual");
const CELL_W: i32 = 84;
const CELL_H: i32 = 78;
const TITLE_H: i32 = 30;

#[derive(Clone, Debug, PartialEq)]
pub struct VGroup {
    pub title: String,
    pub rect: RECT,
    pub items: Vec<PathBuf>,
}

struct Win {
    hwnd: HWND,
    group: VGroup,
    icons: Vec<HICON>,
}

thread_local! {
    static WINS: RefCell<Vec<Win>> = const { RefCell::new(Vec::new()) };
}

fn file() -> PathBuf {
    vitral_core::paths::data_dir().join("area_de_trabalho").join("grupos_virtuais.txt")
}

pub fn to_text(groups: &[VGroup]) -> String {
    let mut s = String::new();
    for g in groups {
        s.push_str(&format!("#\t{}\t{}\t{}\t{}\t{}\n", g.rect.left, g.rect.top, g.rect.right, g.rect.bottom, g.title));
        for i in &g.items {
            s.push_str(&format!("{}\n", i.display()));
        }
    }
    s
}

pub fn from_text(t: &str) -> Vec<VGroup> {
    let mut out: Vec<VGroup> = Vec::new();
    for l in t.lines() {
        if let Some(rest) = l.strip_prefix("#\t") {
            let v: Vec<&str> = rest.splitn(5, '\t').collect();
            if v.len() == 5 {
                let n = |i: usize| v[i].parse::<i32>().unwrap_or(0);
                out.push(VGroup { title: v[4].to_string(), rect: RECT { left: n(0), top: n(1), right: n(2), bottom: n(3) }, items: Vec::new() });
            }
        } else if !l.trim().is_empty() {
            if let Some(g) = out.last_mut() {
                g.items.push(PathBuf::from(l));
            }
        }
    }
    out
}

pub fn load() -> Vec<VGroup> {
    std::fs::read_to_string(file()).map(|t| from_text(&t)).unwrap_or_default()
}

fn save_all() {
    let groups: Vec<VGroup> = WINS.with(|w| w.borrow().iter().map(|w| w.group.clone()).collect());
    let f = file();
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if groups.is_empty() {
        let _ = std::fs::remove_file(f);
    } else {
        let _ = vitral_core::safefile::write(&f, to_text(&groups));
    }
}

fn icon_for(p: &Path) -> HICON {
    unsafe {
        let mut info = SHFILEINFOW::default();
        let wide = HSTRING::from(p.as_os_str());
        SHGetFileInfoW(&wide, Default::default(), Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON);
        info.hIcon
    }
}

fn free_icons(v: &mut Vec<HICON>) {
    for h in v.drain(..) {
        if !h.is_invalid() {
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
    }
}

/// Mostra os grupos guardados (ao abrir o Vitral).
pub fn show_all() {
    for g in load() {
        open_window(g);
    }
}

/// Fecha as janelas (ao sair). Os grupos continuam guardados.
pub fn hide_all() {
    let list: Vec<HWND> = WINS.with(|w| w.borrow().iter().map(|w| w.hwnd).collect());
    for h in list {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

/// Grupo novo perto do ponteiro.
pub fn create(title: &str) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as i32 };
    let (w, h) = (CELL_W * 4 * dpi / 96 + 16, (TITLE_H + CELL_H * 2) * dpi / 96 + 16);
    let g = VGroup { title: title.to_string(), rect: RECT { left: p.x - w / 2, top: p.y - 20, right: p.x + w / 2, bottom: p.y - 20 + h }, items: Vec::new() };
    open_window(g);
    save_all();
}

fn open_window(g: VGroup) {
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            style: CS_DBLCLKS,
            ..Default::default()
        });
        // Dono = a área de trabalho: fica de pé com Windows + D e sempre no fundo.
        let owner = FindWindowW(w!("Progman"), None).ok();
        let r = g.rect;
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_ACCEPTFILES,
            CLASS,
            &HSTRING::from(g.title.as_str()),
            WS_POPUP,
            r.left,
            r.top,
            (r.right - r.left).max(120),
            (r.bottom - r.top).max(80),
            owner,
            None,
            Some(module.into()),
            None,
        ) else {
            return;
        };
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
        DragAcceptFiles(hwnd, true);
        let icons = g.items.iter().map(|p| icon_for(p)).collect();
        WINS.with(|w| w.borrow_mut().push(Win { hwnd, group: g, icons }));
        let _ = SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
    }
}

fn with<R>(hwnd: HWND, f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    WINS.with(|w| w.borrow_mut().iter_mut().find(|x| x.hwnd == hwnd).map(f))
}

fn scale(hwnd: HWND) -> i32 {
    unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32 }
}

/// Qual item está no ponto (coordenadas da janela).
fn item_at(hwnd: HWND, x: i32, y: i32) -> Option<usize> {
    let d = scale(hwnd);
    let (cw, ch, th) = (CELL_W * d / 96, CELL_H * d / 96, TITLE_H * d / 96);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    if y < th || x < 8 {
        return None;
    }
    let cols = ((rc.right - 16) / cw).max(1);
    let (c, r) = ((x - 8) / cw, (y - th) / ch);
    if c >= cols {
        return None;
    }
    let i = (r * cols + c) as usize;
    with(hwnd, |w| w.group.items.len()).filter(|n| i < *n).map(|_| i)
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let mem = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
        let oldbmp = SelectObject(mem, bmp.into());
        let d = scale(hwnd);
        let dark = !crate::appearance::light();
        let (bg, band, fg) = if dark { (0x00261F1C, 0x00352C28, 0x00F0F0F0) } else { (0x00F6F3F0, 0x00E6E0DA, 0x00202020) };
        let b = CreateSolidBrush(COLORREF(bg));
        FillRect(mem, &rc, b);
        let _ = DeleteObject(b.into());
        let th = TITLE_H * d / 96;
        let band_b = CreateSolidBrush(COLORREF(band));
        FillRect(mem, &RECT { bottom: th, ..rc }, band_b);
        let _ = DeleteObject(band_b.into());
        SetBkMode(mem, TRANSPARENT);
        SetTextColor(mem, COLORREF(fg));
        let title_font = CreateFontW(-(13 * d / 96), 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        let small = CreateFontW(-(11 * d / 96), 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
        let oldf = SelectObject(mem, title_font.into());
        let (title, items, icons) = with(hwnd, |w| (w.group.title.clone(), w.group.items.clone(), w.icons.clone())).unwrap_or_default();
        let mut wide: Vec<u16> = title.encode_utf16().collect();
        let mut tr = RECT { left: 12 * d / 96, top: 0, right: rc.right - 10, bottom: th };
        DrawTextW(mem, &mut wide, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(mem, small.into());
        let (cw, ch) = (CELL_W * d / 96, CELL_H * d / 96);
        let cols = ((rc.right - 16) / cw).max(1);
        if items.is_empty() {
            let hint = vitral_core::i18n::tr("Arraste arquivos, pastas ou programas para cá");
            let mut wide: Vec<u16> = hint.encode_utf16().collect();
            let mut r = RECT { left: 10, top: th + 8, right: rc.right - 10, bottom: rc.bottom - 8 };
            DrawTextW(mem, &mut wide, &mut r, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
        }
        let isz = 32 * d / 96;
        for (i, p) in items.iter().enumerate() {
            let (c, r) = (i as i32 % cols, i as i32 / cols);
            let (x, y) = (8 + c * cw, th + r * ch);
            if y > rc.bottom {
                break;
            }
            if let Some(ic) = icons.get(i).filter(|h| !h.is_invalid()) {
                let _ = DrawIconEx(mem, x + (cw - isz) / 2, y + 6 * d / 96, *ic, isz, isz, 0, None, DI_NORMAL);
            }
            let name = p.file_stem().or(p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string());
            let mut wide: Vec<u16> = name.encode_utf16().collect();
            let mut tr = RECT { left: x + 2, top: y + isz + 10 * d / 96, right: x + cw - 2, bottom: y + ch - 2 };
            DrawTextW(mem, &mut wide, &mut tr, DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX | DT_EDITCONTROL);
        }
        SelectObject(mem, oldf);
        let _ = DeleteObject(title_font.into());
        let _ = DeleteObject(small.into());
        let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, oldbmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn menu(hwnd: HWND, x: i32, y: i32) {
    use vitral_core::i18n::tr;
    let item = item_at(hwnd, x, y);
    unsafe {
        let Ok(m) = CreatePopupMenu() else { return };
        if item.is_some() {
            let _ = AppendMenuW(m, MF_STRING, 1, &HSTRING::from(tr("Abrir").as_ref()));
            let _ = AppendMenuW(m, MF_STRING, 2, &HSTRING::from(tr("Tirar do grupo").as_ref()));
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
        }
        let _ = AppendMenuW(m, MF_STRING, 3, &HSTRING::from(tr("Apagar este grupo").as_ref()));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY, p.x, p.y, Some(0), hwnd, None).0;
        let _ = DestroyMenu(m);
        match (id, item) {
            (1, Some(i)) => open_item(hwnd, i),
            (2, Some(i)) => {
                with(hwnd, |w| {
                    w.group.items.remove(i);
                    let ic = w.icons.remove(i);
                    if !ic.is_invalid() {
                        let _ = DestroyIcon(ic);
                    }
                });
                save_all();
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            (3, _) => {
                let text = HSTRING::from(tr("Apagar este grupo? Os arquivos não são apagados, só o painel.").as_ref());
                let title = HSTRING::from("VitralNT");
                if MessageBoxW(Some(hwnd), &text, &title, MB_YESNO | MB_ICONQUESTION) == IDYES {
                    // Fechar a janela já a tira da lista (e solta os ícones); depois guarda.
                    let _ = DestroyWindow(hwnd);
                    save_all();
                }
            }
            _ => {}
        }
    }
}

fn open_item(hwnd: HWND, i: usize) {
    if let Some(p) = with(hwnd, |w| w.group.items.get(i).cloned()).flatten() {
        crate::apps::launch(&p.to_string_lossy());
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
        match msg {
            WM_PAINT => {
                paint(hwnd);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            // Sempre no fundo, junto da área de trabalho.
            WM_WINDOWPOSCHANGING => {
                let p = &mut *(lp.0 as *mut WINDOWPOS);
                if p.flags.0 & SWP_NOZORDER.0 == 0 {
                    p.hwndInsertAfter = HWND_BOTTOM;
                }
                LRESULT(0)
            }
            WM_NCHITTEST => {
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let e = 8;
                let th = TITLE_H * scale(hwnd) / 96;
                let (l, t, rr, b) = (x < r.left + e, y < r.top + e, x >= r.right - e, y >= r.bottom - e);
                let hit = match (l, t, rr, b) {
                    (_, _, true, true) => HTBOTTOMRIGHT,
                    (true, _, _, true) => HTBOTTOMLEFT,
                    (true, _, _, _) => HTLEFT,
                    (_, _, true, _) => HTRIGHT,
                    (_, _, _, true) => HTBOTTOM,
                    _ if y < r.top + th => HTCAPTION,
                    _ => HTCLIENT,
                };
                LRESULT(hit as isize)
            }
            WM_SIZE => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                with(hwnd, |w| w.group.rect = r);
                save_all();
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if let Some(i) = item_at(hwnd, x, y) {
                    open_item(hwnd, i);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                menu(hwnd, x, y);
                LRESULT(0)
            }
            WM_NCRBUTTONUP => {
                menu(hwnd, -1, -1);
                LRESULT(0)
            }
            WM_DROPFILES => {
                let drop = HDROP(wp.0 as *mut _);
                let n = DragQueryFileW(drop, u32::MAX, None);
                let mut added = Vec::new();
                for i in 0..n {
                    let mut buf = vec![0u16; 1024];
                    let len = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                    added.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
                }
                DragFinish(drop);
                with(hwnd, |w| {
                    for p in added {
                        if !w.group.items.contains(&p) {
                            w.icons.push(icon_for(&p));
                            w.group.items.push(p);
                        }
                    }
                });
                save_all();
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_DESTROY => {
                WINS.with(|w| {
                    let mut w = w.borrow_mut();
                    if let Some(i) = w.iter().position(|x| x.hwnd == hwnd) {
                        let mut win = w.remove(i);
                        free_icons(&mut win.icons);
                    }
                });
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_groups_round_trip() {
        let g = vec![
            VGroup { title: "Trabalho".into(), rect: RECT { left: -800, top: 10, right: -400, bottom: 300 }, items: vec![PathBuf::from(r"C:\Program Files\App\app.exe"), PathBuf::from(r"D:\Projetos")] },
            VGroup { title: "Vazio".into(), rect: RECT { left: 0, top: 0, right: 200, bottom: 100 }, items: vec![] },
        ];
        assert_eq!(from_text(&to_text(&g)), g);
    }
}
