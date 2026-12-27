//! Prateleira de arquivos (solte arquivos na ilha ou na busca, arraste de volta para onde quiser)
//! e imagens copiadas no histórico.
//!
//! As imagens copiadas ficam numa pasta temporária, não na memória: um print de 2560×1080 ocupa
//! 11 MB. A pasta é limpa ao abrir e ao fechar o Vitral, e guarda no máximo `MAX_IMAGES`.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::UI::Shell::*;
use windows::core::*;

pub const MAX_IMAGES: usize = 6;
pub const MAX_SHELF: usize = 30;
const CF_DIB: u32 = 8;

// ---------- Prateleira ----------

pub struct Shelf {
    pub files: Vec<PathBuf>,
    path: PathBuf,
}

impl Shelf {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join("prateleira.txt");
        let files = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .collect();
        Self { files, path }
    }

    fn save(&self) {
        let body: String = self.files.iter().map(|p| format!("{}\n", p.display())).collect();
        let _ = vitral_core::safefile::write(&self.path, body);
    }

    /// Junta arquivos à prateleira (os novos ficam no começo).
    pub fn add(&mut self, files: Vec<PathBuf>) {
        for f in files.into_iter().rev() {
            self.files.retain(|x| x != &f);
            self.files.insert(0, f);
        }
        self.files.truncate(MAX_SHELF);
        self.save();
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.files.len() {
            self.files.remove(i);
            self.save();
        }
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.save();
    }
}

/// Arquivos soltos numa janela (WM_DROPFILES).
pub fn dropped(wp: usize) -> Vec<PathBuf> {
    let h = HDROP(wp as *mut _);
    let mut out = Vec::new();
    unsafe {
        let n = DragQueryFileW(h, u32::MAX, None);
        for i in 0..n {
            let len = DragQueryFileW(h, i, None) as usize;
            let mut buf = vec![0u16; len + 1];
            DragQueryFileW(h, i, Some(&mut buf));
            out.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
        }
        DragFinish(h);
    }
    out
}

/// Arquivos soltos e o ponto (pixels, relativo à janela) onde foram soltos.
pub fn dropped_at(wp: usize) -> (Vec<PathBuf>, (i32, i32)) {
    let mut p = windows::Win32::Foundation::POINT::default();
    unsafe {
        let _ = DragQueryPoint(HDROP(wp as *mut _), &mut p);
    }
    (dropped(wp), (p.x, p.y))
}

/// Copia arquivos para uma pasta, com a janela de progresso do Windows e "Desfazer".
pub fn copy_into(files: &[PathBuf], dir: &Path) -> bool {
    let mut from: Vec<u16> = Vec::new();
    for f in files {
        from.extend(f.as_os_str().encode_wide());
        from.push(0);
    }
    from.push(0);
    let mut to: Vec<u16> = dir.as_os_str().encode_wide().collect();
    to.extend([0, 0]);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_COPY,
        pFrom: PCWSTR(from.as_ptr()),
        pTo: PCWSTR(to.as_ptr()),
        fFlags: (FOF_ALLOWUNDO.0 as u16) | (FOF_RENAMEONCOLLISION.0 as u16),
        ..Default::default()
    };
    unsafe { SHFileOperationW(&mut op) == 0 && !op.fAnyOperationsAborted.as_bool() }
}

/// Deixa a janela receber arquivos soltos, mesmo que um programa com mais permissão esteja aberto.
pub fn accept_drops(hwnd: HWND) {
    use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW};
    unsafe {
        DragAcceptFiles(hwnd, true);
        for m in [0x0233u32 /* WM_DROPFILES */, 0x004A /* WM_COPYDATA */, 0x0049 /* WM_COPYGLOBALDATA */] {
            let _ = ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, None);
        }
    }
}

/// Começa a arrastar um arquivo para fora (para o Explorer, um chat de IA, um e-mail...).
pub fn drag_out(file: &Path) {
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(file.as_os_str()), None) else { return };
        if let Ok(data) = item.BindToHandler::<_, windows::Win32::System::Com::IDataObject>(None, &BHID_DataObject) {
            let effects = windows::Win32::System::Ole::DROPEFFECT_COPY | windows::Win32::System::Ole::DROPEFFECT_LINK;
            let _ = SHDoDragDrop(None, &data, None, effects);
        }
    }
}

// ---------- Imagens copiadas ----------

#[derive(Clone)]
pub struct ClipImage {
    pub path: PathBuf,
    pub w: i32,
    pub h: i32,
}

pub fn images_dir() -> PathBuf {
    std::env::temp_dir().join("VitralNT").join("copias")
}

/// Apaga as imagens guardadas (ao abrir e ao fechar o Vitral).
pub fn clear_images() {
    let _ = std::fs::remove_dir_all(images_dir());
}

/// Se a área de transferência tem uma imagem (que pode ir para o histórico), salva num .bmp.
/// Chamar com a área de transferência ainda fechada.
pub fn save_clipboard_image(owner: HWND, n: u64) -> Option<ClipImage> {
    unsafe {
        let fmt = |s: PCWSTR| RegisterClipboardFormatW(s);
        if IsClipboardFormatAvailable(fmt(w!("ExcludeClipboardContentFromMonitorProcessing"))).is_ok()
            || IsClipboardFormatAvailable(fmt(w!("Clipboard Viewer Ignore"))).is_ok()
            || IsClipboardFormatAvailable(CF_DIB).is_err()
        {
            return None;
        }
        let history = fmt(w!("CanIncludeInClipboardHistory"));
        let mut opened = false;
        for _ in 0..4 {
            if OpenClipboard(Some(owner)).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return None;
        }
        let mut allowed = true;
        if let Ok(h) = GetClipboardData(history) {
            let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
            if !p.is_null() {
                allowed = *p != 0;
                let _ = GlobalUnlock(HGLOBAL(h.0));
            }
        }
        let mut dib = Vec::new();
        if allowed {
            if let Ok(h) = GetClipboardData(CF_DIB) {
                let g = HGLOBAL(h.0);
                let size = GlobalSize(g);
                let p = GlobalLock(g) as *const u8;
                // Até 64 MB (um print de 8K); mais que isso não vale guardar.
                if !p.is_null() && size > 40 && size < 64 << 20 {
                    dib = std::slice::from_raw_parts(p, size).to_vec();
                }
                let _ = GlobalUnlock(g);
            }
        }
        let _ = CloseClipboard();
        if dib.len() < 40 {
            return None;
        }
        let header = u32::from_le_bytes(dib[0..4].try_into().ok()?) as usize;
        let w = i32::from_le_bytes(dib[4..8].try_into().ok()?);
        let h = i32::from_le_bytes(dib[8..12].try_into().ok()?).abs();
        let bits = u16::from_le_bytes(dib[14..16].try_into().ok()?) as usize;
        let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
        let used = u32::from_le_bytes(dib[32..36].try_into().ok()?) as usize;
        // Onde começam os pixels: depois do cabeçalho, das máscaras e da paleta.
        let masks = if compression == 3 && header == 40 { 12 } else { 0 };
        let palette = if bits <= 8 { (if used == 0 { 1 << bits } else { used }) * 4 } else { used * 4 };
        let offset = 14 + header + masks + palette;
        let mut file = Vec::with_capacity(dib.len() + 14);
        file.extend_from_slice(b"BM");
        file.extend_from_slice(&((dib.len() + 14) as u32).to_le_bytes());
        file.extend_from_slice(&[0, 0, 0, 0]);
        file.extend_from_slice(&(offset as u32).to_le_bytes());
        file.extend_from_slice(&dib);
        let dir = images_dir();
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("imagem-{n}.bmp"));
        std::fs::write(&path, file).ok()?;
        Some(ClipImage { path, w, h })
    }
}

/// Põe uma imagem guardada de volta na área de transferência.
pub fn copy_image(owner: HWND, img: &ClipImage) -> bool {
    let Ok(file) = std::fs::read(&img.path) else { return false };
    if file.len() <= 14 {
        return false;
    }
    let dib = &file[14..];
    unsafe {
        let mut opened = false;
        for _ in 0..6 {
            if OpenClipboard(Some(owner)).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = false;
        if let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, dib.len()) {
            let p = GlobalLock(g) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(dib.as_ptr(), p, dib.len());
                let _ = GlobalUnlock(g);
                ok = SetClipboardData(CF_DIB, Some(windows::Win32::Foundation::HANDLE(g.0))).is_ok();
            }
        }
        let _ = CloseClipboard();
        ok
    }
}
