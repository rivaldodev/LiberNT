//! Notas flutuantes: bilhetes que ficam por cima das janelas, com o texto salvo sozinho.
//! Janela simples do Windows (caixa de texto nativa); cada nota é um arquivo em
//! `%APPDATA%\Vitral\notas_flutuantes`. Apagar move o arquivo para a pasta "apagadas".

use std::cell::RefCell;
use std::path::PathBuf;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTNota");
const BAR: i32 = 24;
const ID_EDIT: usize = 1;

struct Note {
    hwnd: HWND,
    edit: HWND,
    file: PathBuf,
    dirty: bool,
}

thread_local! {
    static NOTES: RefCell<Vec<Note>> = const { RefCell::new(Vec::new()) };
    static BRUSH: RefCell<Option<(HBRUSH, HFONT)>> = const { RefCell::new(None) };
}

fn dir() -> PathBuf {
    vitral_core::paths::data_dir().join("notas_flutuantes")
}

pub fn count() -> usize {
    NOTES.with(|n| n.borrow().len())
}

/// Abre de novo as notas salvas (ao abrir o Vitral).
pub fn restore() {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "txt") {
            open(p, None);
        }
    }
}

/// Nota nova (com um texto inicial, se veio da busca).
pub fn create(text: &str) {
    let _ = std::fs::create_dir_all(dir());
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let file = dir().join(format!("{stamp}.txt"));
    open(file, Some(text));
}

/// Fecha todas as janelas (o texto já está salvo); elas voltam com `restore`.
pub fn close_all() {
    let hs: Vec<HWND> = NOTES.with(|n| n.borrow().iter().map(|x| x.hwnd).collect());
    for h in hs {
        save(h);
        NOTES.with(|n| n.borrow_mut().retain(|x| x.hwnd != h));
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn parse(text: &str) -> (Option<(i32, i32, i32, i32)>, String) {
    // Primeira linha: "#pos x y w h"; o resto é o texto.
    if let Some(rest) = text.strip_prefix("#pos ") {
        let (head, body) = rest.split_once('\n').unwrap_or((rest, ""));
        let v: Vec<i32> = head.split_whitespace().filter_map(|n| n.parse().ok()).collect();
        if v.len() == 4 {
            return (Some((v[0], v[1], v[2], v[3])), body.to_string());
        }
    }
    (None, text.to_string())
}

fn open(file: PathBuf, initial: Option<&str>) {
    let saved = std::fs::read_to_string(&file).unwrap_or_default();
    let (pos, body) = parse(&saved.replace("\r\n", "\n"));
    let body = initial.map(str::to_string).unwrap_or(body);
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let (x, y, w, h) = pos.unwrap_or_else(|| {
            let mut p = windows::Win32::Foundation::POINT::default();
            let _ = GetCursorPos(&mut p);
            let n = count() as i32 * 28;
            (p.x - 120 + n, p.y - 40 + n, 260, 220)
        });
        let Ok(hwnd) = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, CLASS, w!("Nota — VitralNT"), WS_POPUP | WS_THICKFRAME, x, y, w, h, None, None, Some(module.into()), None) else { return };
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            &HSTRING::from(body.replace('\n', "\r\n")),
            WS_CHILD | WS_VISIBLE | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
            6,
            BAR,
            w - 12,
            h - BAR - 6,
            Some(hwnd),
            Some(HMENU(ID_EDIT as *mut _)),
            Some(module.into()),
            None,
        )
        .unwrap_or_default();
        let font = BRUSH.with(|b| {
            b.borrow_mut()
                .get_or_insert_with(|| {
                    let brush = CreateSolidBrush(COLORREF(0x0026_2a30));
                    let font = CreateFontW(-15, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
                    (brush, font)
                })
                .1
        });
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
        NOTES.with(|n| n.borrow_mut().push(Note { hwnd, edit, file, dirty: initial.is_some() }));
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        if initial.is_some() {
            save(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(edit));
        }
    }
}

fn save(hwnd: HWND) {
    NOTES.with(|n| {
        let mut n = n.borrow_mut();
        let Some(note) = n.iter_mut().find(|x| x.hwnd == hwnd) else { return };
        unsafe {
            let len = GetWindowTextLengthW(note.edit) as usize;
            let mut buf = vec![0u16; len + 1];
            let got = GetWindowTextW(note.edit, &mut buf) as usize;
            let text = String::from_utf16_lossy(&buf[..got]).replace("\r\n", "\n");
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let _ = std::fs::create_dir_all(dir());
            let _ = vitral_core::safefile::write(&note.file, format!("#pos {} {} {} {}\n{text}", r.left, r.top, r.right - r.left, r.bottom - r.top));
        }
        note.dirty = false;
    });
}

/// Fechar no ×: a nota vai para "apagadas" (dá para recuperar abrindo a pasta).
fn delete(hwnd: HWND) {
    save(hwnd);
    let file = NOTES.with(|n| n.borrow().iter().find(|x| x.hwnd == hwnd).map(|x| x.file.clone()));
    if let Some(f) = file {
        let bin = dir().join("apagadas");
        let _ = std::fs::create_dir_all(&bin);
        if let Some(name) = f.file_name() {
            let _ = std::fs::rename(&f, bin.join(name));
        }
    }
    NOTES.with(|n| n.borrow_mut().retain(|x| x.hwnd != hwnd));
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    free_if_empty();
}

fn free_if_empty() {
    if count() == 0 {
        BRUSH.with(|b| {
            if let Some((brush, font)) = b.borrow_mut().take() {
                unsafe {
                    let _ = DeleteObject(brush.into());
                    let _ = DeleteObject(font.into());
                }
            }
        });
    }
}

fn close_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    RECT { left: r.right - BAR - 2, top: 0, right: r.right, bottom: BAR }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                if let Some((brush, font)) = BRUSH.with(|b| *b.borrow()) {
                    FillRect(hdc, &r, brush);
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(0x00b0_b0b0));
                    let old = SelectObject(hdc, font.into());
                    let mut c = close_rect(hwnd);
                    let mut x = "✕".encode_utf16().collect::<Vec<u16>>();
                    DrawTextW(hdc, &mut x, &mut c, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                    let mut t = RECT { left: 8, top: 0, right: r.right - BAR, bottom: BAR };
                    let mut title = vitral_core::i18n::tr("Nota").as_ref().encode_utf16().collect::<Vec<u16>>();
                    DrawTextW(hdc, &mut title, &mut t, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                    SelectObject(hdc, old);
                }
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wp.0 as *mut _);
                SetTextColor(hdc, COLORREF(0x00f0_f0f0));
                SetBkColor(hdc, COLORREF(0x0026_2a30));
                LRESULT(BRUSH.with(|b| b.borrow().map(|x| x.0 .0 as isize).unwrap_or(0)))
            }
            // A faixa de cima arrasta; o × fecha.
            WM_NCHITTEST => {
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                if r.0 == HTCLIENT as isize {
                    let mut p = windows::Win32::Foundation::POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                    let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
                    let c = close_rect(hwnd);
                    if p.y < BAR && !(p.x >= c.left && p.x < c.right) {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
                r
            }
            WM_LBUTTONUP => {
                let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
                let c = close_rect(hwnd);
                if x >= c.left && x < c.right && y < c.bottom {
                    delete(hwnd);
                }
                LRESULT(0)
            }
            WM_SIZE => {
                let (w, h) = ((lp.0 & 0xffff) as i32, ((lp.0 >> 16) & 0xffff) as i32);
                if let Some(e) = NOTES.with(|n| n.borrow().iter().find(|x| x.hwnd == hwnd).map(|x| x.edit)) {
                    let _ = MoveWindow(e, 6, BAR, (w - 12).max(10), (h - BAR - 6).max(10), true);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_COMMAND if (wp.0 >> 16) as u32 == EN_CHANGE => {
                NOTES.with(|n| {
                    if let Some(x) = n.borrow_mut().iter_mut().find(|x| x.hwnd == hwnd) {
                        x.dirty = true;
                    }
                });
                // Salva 1 s depois da última tecla.
                SetTimer(Some(hwnd), 1, 1000, None);
                LRESULT(0)
            }
            WM_TIMER => {
                let _ = KillTimer(Some(hwnd), 1);
                save(hwnd);
                LRESULT(0)
            }
            WM_EXITSIZEMOVE | WM_KILLFOCUS => {
                save(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn position_line_is_read_back() {
        let (pos, body) = super::parse("#pos 10 20 300 200\nlinha 1\nlinha 2");
        assert_eq!(pos, Some((10, 20, 300, 200)));
        assert_eq!(body, "linha 1\nlinha 2");
        assert_eq!(super::parse("sem posição").0, None);
    }
}
