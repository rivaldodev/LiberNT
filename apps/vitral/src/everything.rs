//! Busca de arquivos pelo Everything (voidtools), quando ele está aberto: acha qualquer arquivo
//! do PC na hora, sem o Vitral precisar montar uma lista própria.
//!
//! Conversa com o Everything pela troca de mensagens que ele documenta (WM_COPYDATA, "QUERY2").
//! Cada busca roda num thread curto, com uma janela só de mensagens para receber a resposta,
//! assim a janela da busca nunca fica esperando.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const QUERY2W: usize = 18;
const REPLY_ID: u32 = 0x5649_5452; // "VITR"
const REQUEST_FULL_PATH: u32 = 0x0000_0004;
const SORT_DATE_MODIFIED_DESC: u32 = 14;
const ITEM_FOLDER: u32 = 0x1;
const EXCLUDE: &str = r#"!"\target\" !"\node_modules\" !"\.git\" !"\AppData\" !"C:\Windows\" !"C:\ProgramData\" !"$Recycle.Bin" !"\.cargo\" !"\.rustup\" !"\__pycache__\" !"\.venv\" !"\site-packages\" !ext:pdb;d;pf;tmp;rlib;rmeta"#;

/// Resultado da última busca no Everything.
#[derive(Default)]
pub struct Results {
    /// Texto buscado e o número da busca (para ignorar respostas atrasadas).
    pub query: String,
    pub generation: u64,
    pub items: Vec<(PathBuf, bool)>,
}

/// O Everything está aberto?
pub fn available() -> bool {
    target().is_some()
}

fn target() -> Option<HWND> {
    unsafe {
        for class in [w!("EVERYTHING_TASKBAR_NOTIFICATION"), w!("EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)")] {
            if let Ok(h) = FindWindowW(class, PCWSTR::null()) {
                if !h.is_invalid() {
                    return Some(h);
                }
            }
        }
        None
    }
}

/// Pede uma busca. A resposta vai para `out` e a janela `notify` recebe `msg`.
pub fn query(text: String, generation: u64, max: u32, out: Arc<Mutex<Results>>, notify: HWND, msg: u32) {
    let notify = notify.0 as isize;
    let _ = std::thread::Builder::new().name("everything".into()).stack_size(256 * 1024).spawn(move || {
        let items = run(&text, max).unwrap_or_default();
        let mut r = out.lock().unwrap();
        // Uma busca mais nova já respondeu: esta fica de fora.
        if generation < r.generation {
            return;
        }
        *r = Results { query: text, generation, items };
        drop(r);
        unsafe {
            let _ = PostMessageW(Some(HWND(notify as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    });
}

thread_local! {
    static REPLY: std::cell::RefCell<Option<Vec<(PathBuf, bool)>>> = const { std::cell::RefCell::new(None) };
}

unsafe extern "system" fn reply_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COPYDATA {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            if cds.dwData == REPLY_ID as usize && !cds.lpData.is_null() {
                let data = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
                let list = parse(data);
                REPLY.with(|r| *r.borrow_mut() = Some(list));
            }
            return LRESULT(1);
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

fn run(text: &str, max: u32) -> Option<Vec<(PathBuf, bool)>> {
    let ev = target()?;
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        let class = w!("VitralNTEverythingReply");
        let wc = WNDCLASSW { lpfnWndProc: Some(reply_proc), hInstance: inst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc); // a segunda vez falha e tudo bem
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!(""), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(inst.into()), None).ok()?;
        // O Everything responde com WM_COPYDATA; deixa a mensagem passar mesmo com níveis diferentes.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        REPLY.with(|r| *r.borrow_mut() = None);

        // EVERYTHING_IPC_QUERY2: 7 números de 32 bits e o texto (UTF-16, com zero no fim).
        let mut buf: Vec<u8> = Vec::new();
        for v in [hwnd.0 as usize as u32, REPLY_ID, 0, 0, max, REQUEST_FULL_PATH, SORT_DATE_MODIFIED_DESC] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        // Deixa de fora pastas internas (de programas, do Windows e de programação).
        let full = format!("{text} {EXCLUDE}");
        for u in full.encode_utf16().chain(std::iter::once(0)) {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        let cds = COPYDATASTRUCT { dwData: QUERY2W, cbData: buf.len() as u32, lpData: buf.as_mut_ptr() as *mut _ };
        let mut res = 0usize;
        let sent = SendMessageTimeoutW(ev, WM_COPYDATA, WPARAM(hwnd.0 as usize), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, 1000, Some(&mut res));
        let mut out = None;
        if sent.0 != 0 && res != 0 {
            // Espera a resposta (no máximo 1,5 s).
            let end = Instant::now() + Duration::from_millis(1500);
            let mut msg = MSG::default();
            while Instant::now() < end {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                out = REPLY.with(|r| r.borrow_mut().take());
                if out.is_some() {
                    break;
                }
                let _ = MsgWaitForMultipleObjects(None, false, 30, QS_ALLINPUT);
            }
        }
        let _ = DestroyWindow(hwnd);
        out
    }
}

/// Lê a resposta EVERYTHING_IPC_LIST2.
fn parse(d: &[u8]) -> Vec<(PathBuf, bool)> {
    let u32_at = |o: usize| d.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let Some(n) = u32_at(4) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0..n as usize {
        let base = 20 + i * 8;
        let (Some(flags), Some(off)) = (u32_at(base), u32_at(base + 4)) else { break };
        let off = off as usize;
        let Some(len) = u32_at(off) else { break };
        let start = off + 4;
        let Some(bytes) = d.get(start..start + len as usize * 2) else { break };
        let w: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        out.push((PathBuf::from(String::from_utf16_lossy(&w)), flags & ITEM_FOLDER != 0));
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn le_resposta() {
        // Lista com 1 item: "C:\a.txt", arquivo.
        let name: Vec<u16> = "C:\\a.txt".encode_utf16().collect();
        let mut d = Vec::new();
        for v in [1u32, 1, 0, 4, 14] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&28u32.to_le_bytes());
        d.extend_from_slice(&(name.len() as u32).to_le_bytes());
        for u in &name {
            d.extend_from_slice(&u.to_le_bytes());
        }
        d.extend_from_slice(&[0, 0]);
        let r = super::parse(&d);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].0.to_string_lossy(), "C:\\a.txt");
        assert!(!r[0].1);
    }
}

#[cfg(test)]
mod live {
    /// Teste manual (só lê): manda ao Everything aberto a busca de VITRAL_TESTE_EV e mostra quantos achou.
    #[test]
    #[ignore]
    fn smart_query() {
        let q = std::env::var("VITRAL_TESTE_EV").unwrap();
        let r = super::run(&q, 5);
        println!("{q} => {:?}", r.map(|v| v.len()));
    }
}
