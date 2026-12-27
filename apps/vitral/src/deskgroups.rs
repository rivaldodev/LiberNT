//! Área de trabalho, parte 2 (tudo desligado até o usuário pedir):
//! - Regras para arquivos novos: um arquivo que aparece na área de trabalho vai para dentro do
//!   grupo do tipo dele (um .pdf novo vai para "Documentos"). Uma thread espera o Windows avisar
//!   (ReadDirectoryChangesW): parada, não gasta CPU.
//! - Área temporária: pasta "Temporário (Vitral)" na área de trabalho; o que está nela há mais de
//!   N dias vai para a Lixeira (dá para recuperar).
//! - Editar grupos: os grupos de vidro viram molduras que dá para arrastar e mudar de tamanho;
//!   os ícones de dentro vão junto.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::CancelIoEx;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

pub const WM_APP_DESK_NEW: u32 = WM_APP + 65;

pub fn desktop_dir() -> Option<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

// ---------- Regras para arquivos novos ----------

static NEW: Mutex<Vec<String>> = Mutex::new(Vec::new());
static WATCH: Mutex<Option<isize>> = Mutex::new(None);

/// Começa a vigiar a área de trabalho (avisa `target` com WM_APP_DESK_NEW).
pub fn start_rules(target: HWND) {
    let Ok(mut slot) = WATCH.lock() else { return };
    if slot.is_some() {
        return;
    }
    let Some(dir) = desktop_dir() else { return };
    let handle = unsafe {
        CreateFileW(
            &HSTRING::from(dir.as_os_str()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    let Ok(handle) = handle else { return };
    *slot = Some(handle.0 as isize);
    let target = target.0 as isize;
    let raw = handle.0 as isize;
    let ok = std::thread::Builder::new().name("area-de-trabalho".into()).spawn(move || {
        let h = HANDLE(raw as *mut _);
        let mut buf = vec![0u32; 16 * 1024];
        loop {
            let mut got = 0u32;
            let r = unsafe {
                ReadDirectoryChangesW(h, buf.as_mut_ptr() as *mut _, (buf.len() * 4) as u32, false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME, Some(&mut got), None, None)
            };
            if r.is_err() {
                break;
            }
            if got == 0 {
                continue;
            }
            let mut names = Vec::new();
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got as usize) };
            let mut off = 0usize;
            while off + 12 <= bytes.len() {
                let next = u32::from_le_bytes(bytes[off..off + 4].try_into().unwrap_or_default()) as usize;
                let action = u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap_or_default());
                let len = u32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap_or_default()) as usize;
                if off + 12 + len <= bytes.len() && (action == FILE_ACTION_ADDED.0 || action == FILE_ACTION_RENAMED_NEW_NAME.0) {
                    let wide: Vec<u16> = bytes[off + 12..off + 12 + len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    names.push(String::from_utf16_lossy(&wide));
                }
                if next == 0 {
                    break;
                }
                off += next;
            }
            if !names.is_empty() {
                if let Ok(mut q) = NEW.lock() {
                    q.extend(names);
                    q.truncate(200);
                }
                unsafe {
                    let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_DESK_NEW, WPARAM(0), LPARAM(0));
                }
            }
        }
        unsafe {
            let _ = CloseHandle(h);
        }
    });
    if ok.is_err() {
        unsafe {
            let _ = CloseHandle(handle);
        }
        *slot = None;
    }
}

pub fn stop_rules() {
    if let Some(raw) = WATCH.lock().ok().and_then(|mut s| s.take()) {
        unsafe {
            // A thread acorda com erro e fecha o arquivo ela mesma.
            let _ = CancelIoEx(HANDLE(raw as *mut _), None);
        }
    }
}

/// Primeira célula livre dentro do grupo (coordenadas dos ícones), de cima para baixo.
pub fn free_cell(group: RECT, cell: (i32, i32), title_h: i32, taken: &[POINT]) -> Option<POINT> {
    let (cw, ch) = cell;
    let mut x = group.left + 4;
    while x + cw <= group.right + 4 {
        let mut y = group.top + title_h;
        while y + ch <= group.bottom + 4 {
            let busy = taken.iter().any(|p| p.x >= x - cw / 2 && p.x < x + cw / 2 && p.y >= y - ch / 2 && p.y < y + ch / 2);
            if !busy {
                return Some(POINT { x, y });
            }
            y += ch;
        }
        x += cw;
    }
    None
}

/// Põe os arquivos novos dentro do grupo do tipo deles. Devolve quantos foram, ou None se o
/// usuário ainda está digitando o nome de um arquivo (tentar de novo depois).
pub fn place_new() -> Option<usize> {
    if crate::deskicons::renaming() {
        return None;
    }
    let names: Vec<String> = NEW.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
    if names.is_empty() || crate::deskicons::auto_arrange() {
        return Some(0);
    }
    let groups = crate::fences::load();
    if groups.is_empty() {
        return Some(0);
    }
    let Some(dir) = desktop_dir() else { return Some(0) };
    let mut icons = crate::deskicons::list();
    let cell = crate::deskicons::spacing();
    let mut moved = 0;
    for name in names {
        let path = dir.join(&name);
        let full = path.to_string_lossy().to_string();
        if !icons.iter().any(|i| i.path.eq_ignore_ascii_case(&full)) {
            continue;
        }
        let cat = crate::deskicons::category(&full);
        let Some(g) = groups.iter().find(|g| g.title == cat) else { continue };
        let r = crate::deskicons::to_icon_space(g.rect);
        // Já está dentro do grupo? Deixa.
        if icons.iter().any(|i| i.path.eq_ignore_ascii_case(&full) && i.pos.x >= r.left && i.pos.x < r.right && i.pos.y >= r.top && i.pos.y < r.bottom) {
            continue;
        }
        let taken: Vec<POINT> = icons.iter().filter(|i| !i.path.eq_ignore_ascii_case(&full)).map(|i| i.pos).collect();
        let Some(p) = free_cell(r, cell, 28, &taken) else {
            log::info!("regras: grupo \"{cat}\" cheio, {name} ficou onde estava");
            continue;
        };
        if crate::deskicons::place(&[(full.clone(), p)]) > 0 {
            moved += 1;
            if let Some(i) = icons.iter_mut().find(|i| i.path.eq_ignore_ascii_case(&full)) {
                i.pos = p;
            }
        }
    }
    if moved > 0 {
        log::info!("regras: {moved} arquivo(s) novo(s) no grupo do tipo deles");
    }
    Some(moved)
}

// ---------- Área temporária ----------

fn ledger() -> PathBuf {
    vitral_core::paths::data_dir().join("area_de_trabalho").join("temporaria.txt")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Cria (se faltar) a pasta temporária na área de trabalho e devolve o caminho.
pub fn ensure_temp(name: &str) -> Option<PathBuf> {
    let p = desktop_dir()?.join(name);
    std::fs::create_dir_all(&p).ok()?;
    Some(p)
}

/// Decide o que já passou do prazo: guarda quando cada nome apareceu pela primeira vez.
/// (A data do arquivo não serve: ao mover, ele mantém a data antiga.)
pub fn expired(seen: &mut HashMap<String, u64>, present: &[String], now: u64, days: u64) -> Vec<String> {
    seen.retain(|k, _| present.contains(k));
    for n in present {
        seen.entry(n.clone()).or_insert(now);
    }
    let limit = days * 86_400;
    present.iter().filter(|n| seen.get(*n).is_some_and(|t| now.saturating_sub(*t) >= limit)).cloned().collect()
}

/// Manda para a Lixeira o que está na pasta temporária há mais de `days` dias.
pub fn clean_temp(dir: &Path, days: u64) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else { return 0 };
    let present: Vec<String> = rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    let mut seen: HashMap<String, u64> = std::fs::read_to_string(ledger())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t').and_then(|(t, n)| Some((n.to_string(), t.parse().ok()?))))
        .collect();
    let old = expired(&mut seen, &present, now_secs(), days);
    let mut gone = 0;
    for n in &old {
        if recycle(&dir.join(n)) {
            seen.remove(n);
            gone += 1;
        }
    }
    if let Some(d) = ledger().parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let text: String = seen.iter().map(|(n, t)| format!("{t}\t{n}\n")).collect();
    let _ = std::fs::write(ledger(), text);
    if gone > 0 {
        log::info!("área temporária: {gone} item(ns) para a Lixeira");
    }
    gone
}

fn recycle(p: &Path) -> bool {
    use windows::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW};
    let mut from: Vec<u16> = p.as_os_str().to_string_lossy().encode_utf16().collect();
    from.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        // Disco sem lixeira ou arquivo grande demais para ela: o Windows pergunta em vez de apagar de vez.
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING).0 as u16,
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() }
}

thread_local! {
    static LAST_CLEAN: RefCell<Option<std::time::Instant>> = const { RefCell::new(None) };
}

/// Limpa a pasta temporária no máximo uma vez por hora.
pub fn maybe_clean(dir: &str, days: u64) {
    if dir.is_empty() {
        return;
    }
    let due = LAST_CLEAN.with(|l| l.borrow().is_none_or(|t| t.elapsed().as_secs() >= 3600));
    if due {
        LAST_CLEAN.with(|l| *l.borrow_mut() = Some(std::time::Instant::now()));
        // Pasta grande ou disco dormindo leva segundos: fora da thread da tela.
        let dir = std::path::PathBuf::from(dir);
        std::thread::spawn(move || clean_temp(&dir, days));
    }
}

// ---------- Editar grupos (mover e mudar o tamanho) ----------

const EDIT_CLASS: PCWSTR = w!("VitralNTGrupoEditar");

struct Edit {
    hwnd: HWND,
    idx: usize,
    rect: RECT,
}

thread_local! {
    static EDITING: RefCell<Vec<Edit>> = const { RefCell::new(Vec::new()) };
}

pub fn editing() -> bool {
    EDITING.with(|e| !e.borrow().is_empty())
}

/// Mostra os grupos como molduras arrastáveis. Falso se não houver grupos.
pub fn edit_groups() -> bool {
    if editing() {
        finish_edit();
        return true;
    }
    let groups = crate::fences::load();
    if groups.is_empty() {
        return false;
    }
    crate::fences::hide();
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(edit_proc),
            hInstance: module.into(),
            hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
            lpszClassName: EDIT_CLASS,
            ..Default::default()
        });
        for (idx, g) in groups.iter().enumerate() {
            let r = g.rect;
            let Ok(hwnd) = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                EDIT_CLASS,
                &HSTRING::from(g.title.as_str()),
                WS_POPUP,
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                None,
                None,
                Some(module.into()),
                None,
            ) else {
                continue;
            };
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 170, LWA_ALPHA);
            EDITING.with(|e| e.borrow_mut().push(Edit { hwnd, idx, rect: r }));
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        if let Some(h) = EDITING.with(|e| e.borrow().first().map(|e| e.hwnd)) {
            let _ = SetForegroundWindow(h);
        }
    }
    true
}

pub fn finish_edit() {
    let list: Vec<HWND> = EDITING.with(|e| e.borrow_mut().drain(..).map(|e| e.hwnd).collect());
    for h in list {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
    crate::fences::show(&crate::fences::load(), !crate::appearance::light());
}

/// A moldura parou de mexer: leva os ícones de dentro junto e guarda o grupo novo.
fn moved(hwnd: HWND) {
    let mut now = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut now);
    }
    let Some((idx, old)) = EDITING.with(|e| e.borrow().iter().find(|x| x.hwnd == hwnd).map(|x| (x.idx, x.rect))) else { return };
    if now == old {
        return;
    }
    let (dx, dy) = (now.left - old.left, now.top - old.top);
    let o = crate::deskicons::to_icon_space(old);
    let inside: Vec<(String, POINT)> = crate::deskicons::list()
        .into_iter()
        .filter(|i| i.pos.x >= o.left && i.pos.x < o.right && i.pos.y >= o.top && i.pos.y < o.bottom)
        .map(|i| (i.path, POINT { x: i.pos.x + dx, y: i.pos.y + dy }))
        .collect();
    if (dx, dy) != (0, 0) && !inside.is_empty() {
        crate::deskicons::place(&inside);
    }
    let mut groups = crate::fences::load();
    if let Some(g) = groups.get_mut(idx) {
        g.rect = now;
        crate::fences::save(&groups);
    }
    EDITING.with(|e| {
        if let Some(x) = e.borrow_mut().iter_mut().find(|x| x.hwnd == hwnd) {
            x.rect = now;
        }
    });
}

unsafe extern "system" fn edit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let bg = CreateSolidBrush(COLORREF(0x00503018));
                FillRect(hdc, &rc, bg);
                let _ = DeleteObject(bg.into());
                let edge = CreateSolidBrush(COLORREF(0x00FFC080));
                let _ = FrameRect(hdc, &rc, edge);
                let inner = RECT { left: 1, top: 1, right: rc.right - 1, bottom: rc.bottom - 1 };
                let _ = FrameRect(hdc, &inner, edge);
                let _ = DeleteObject(edge.into());
                let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96) as i32;
                let font = CreateFontW(-(13 * dpi / 96), 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
                let oldf = SelectObject(hdc, font.into());
                SetBkMode(hdc, TRANSPARENT);
                SetTextColor(hdc, COLORREF(0x00FFFFFF));
                let mut title = [0u16; 128];
                let n = GetWindowTextW(hwnd, &mut title) as usize;
                let text = format!(
                    "{}\n\n{}",
                    vitral_core::i18n::tr(&String::from_utf16_lossy(&title[..n])),
                    vitral_core::i18n::tr("Arraste para mover · bordas mudam o tamanho · Esc termina")
                );
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut tr = RECT { left: 10, top: 8, right: rc.right - 10, bottom: rc.bottom - 8 };
                DrawTextW(hdc, &mut wide, &mut tr, DT_WORDBREAK | DT_NOPREFIX);
                SelectObject(hdc, oldf);
                let _ = DeleteObject(font.into());
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_NCHITTEST => {
                let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                let e = 10;
                let (l, t, rr, b) = (x < r.left + e, y < r.top + e, x >= r.right - e, y >= r.bottom - e);
                let hit = match (l, t, rr, b) {
                    (true, true, _, _) => HTTOPLEFT,
                    (_, true, true, _) => HTTOPRIGHT,
                    (true, _, _, true) => HTBOTTOMLEFT,
                    (_, _, true, true) => HTBOTTOMRIGHT,
                    (true, _, _, _) => HTLEFT,
                    (_, true, _, _) => HTTOP,
                    (_, _, true, _) => HTRIGHT,
                    (_, _, _, true) => HTBOTTOM,
                    _ => HTCAPTION,
                };
                LRESULT(hit as isize)
            }
            WM_SIZE => {
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_EXITSIZEMOVE => {
                moved(hwnd);
                LRESULT(0)
            }
            WM_KEYDOWN if wp.0 == 0x1B || wp.0 == 0x0D => {
                finish_edit();
                LRESULT(0)
            }
            WM_NCRBUTTONUP => {
                finish_edit();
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
    fn finds_free_cell_inside_group() {
        let g = RECT { left: 100, top: 0, right: 260, bottom: 328 };
        // Célula 80×100, título 28: primeira coluna x=104, linhas 28, 128, 228.
        let taken = [POINT { x: 104, y: 28 }, POINT { x: 104, y: 128 }];
        assert_eq!(free_cell(g, (80, 100), 28, &taken), Some(POINT { x: 104, y: 228 }));
        let full: Vec<POINT> = [104, 184].iter().flat_map(|&x| [28, 128, 228].map(|y| POINT { x, y })).collect();
        assert_eq!(free_cell(g, (80, 100), 28, &full), None);
    }

    #[test]
    fn temp_area_counts_from_arrival() {
        let mut seen = HashMap::new();
        let files = vec!["a.txt".to_string(), "b.txt".to_string()];
        assert!(expired(&mut seen, &files, 1_000, 7).is_empty());
        // 7 dias depois os dois vencem; um novo, não.
        let later = 1_000 + 7 * 86_400;
        let files2 = vec!["a.txt".to_string(), "c.txt".to_string()];
        assert_eq!(expired(&mut seen, &files2, later, 7), vec!["a.txt".to_string()]);
        assert!(!seen.contains_key("b.txt"));
    }
}
