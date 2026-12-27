//! Expansor de texto: digite uma abreviação (ex.: `;email`) e ela vira o texto completo.
//! Desligado por padrão. Quando ligado, usa um gancho de teclado do Windows (WH_KEYBOARD_LL)
//! numa thread própria, sem injetar nada em outros programas. Guarda só as últimas ~40 letras
//! digitadas, na memória, para comparar com as abreviações; nada é salvo nem registrado.
//! As abreviações ficam em `%APPDATA%\Vitral\expansoes.txt` (uma por linha: `;oi = Olá!`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_EXPAND: u32 = WM_APP + 1;
/// Lê de novo o arquivo (ao trocar de janela: pega o que foi salvo no Bloco de Notas).
const WM_RELOAD: u32 = WM_APP + 2;
const MAX: usize = 40;

static THREAD: AtomicU32 = AtomicU32::new(0);
static RULES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
struct State {
    typed: String,
    fg: isize,
    /// (letras a apagar, texto) esperando o gancho terminar.
    pending: Option<(usize, String)>,
}
static STATE: Mutex<State> = Mutex::new(State { typed: String::new(), fg: 0, pending: None });

pub fn file() -> std::path::PathBuf {
    vitral_core::paths::data_dir().join("expansoes.txt")
}

const EXAMPLE: &str = "# Expansor de texto do VitralNT: uma abreviação por linha, no formato\r\n\
# abreviação = texto\r\n\
# Comece as abreviações com ; para não disparar sem querer. \\n vira uma nova linha.\r\n\
;data = {data}\r\n\
;hora = {hora}\r\n\
;obg = Muito obrigado!\r\n";

/// Lê as abreviações (cria o arquivo de exemplo na primeira vez).
pub fn load() -> usize {
    let path = file();
    if !path.exists() {
        let _ = std::fs::write(&path, EXAMPLE);
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let rules = parse(&text);
    let n = rules.len();
    *RULES.lock().unwrap() = rules;
    n
}

fn parse(text: &str) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(a, b)| (a.trim().to_string(), b.trim().replace("\\n", "\n")))
        .filter(|(a, _)| a.chars().count() >= 2 && !a.contains(char::is_whitespace))
        .collect();
    // A mais longa primeiro: ";email2" ganha de ";email".
    v.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    v
}

/// Texto final: {data} e {hora} viram a data e a hora de agora.
fn fill(text: &str) -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    text.replace("{data}", &format!("{:02}/{:02}/{}", t.wDay, t.wMonth, t.wYear)).replace("{hora}", &format!("{:02}:{:02}", t.wHour, t.wMinute))
}

/// Abreviação que termina o que foi digitado.
fn matches(typed: &str, rules: &[(String, String)]) -> Option<(usize, String)> {
    rules.iter().find(|(a, _)| typed.ends_with(a.as_str())).map(|(a, b)| (a.chars().count(), fill(b)))
}

pub fn running() -> bool {
    THREAD.load(Ordering::Relaxed) != 0
}

pub fn start() {
    if running() {
        return;
    }
    load();
    std::thread::Builder::new()
        .name("expansor".into())
        .spawn(|| unsafe {
            THREAD.store(GetCurrentThreadId(), Ordering::Relaxed);
            let inst = GetModuleHandleW(None).ok();
            let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), inst.map(|h| h.into()), 0) else {
                THREAD.store(0, Ordering::Relaxed);
                return;
            };
            log::info!("expansor de texto ligado ({} abreviações)", RULES.lock().unwrap().len());
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_RELOAD {
                    load();
                }
                if msg.message == WM_EXPAND {
                    let job = STATE.lock().unwrap().pending.take();
                    if let Some((erase, text)) = job {
                        type_out(erase, &text);
                    }
                }
            }
            let _ = UnhookWindowsHookEx(hook);
            THREAD.store(0, Ordering::Relaxed);
            log::info!("expansor de texto desligado");
        })
        .ok();
}

pub fn stop() {
    let t = THREAD.load(Ordering::Relaxed);
    if t != 0 {
        unsafe {
            let _ = PostThreadMessageW(t, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    STATE.lock().unwrap().typed.clear();
}

fn key(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    }
}

fn unicode(u: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wScan: u, dwFlags: KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    }
}

/// Apaga a abreviação e digita o texto (as teclas que o Vitral manda são ignoradas pelo gancho).
fn type_out(erase: usize, text: &str) {
    let mut v = Vec::new();
    for _ in 0..erase {
        v.push(key(VK_BACK.0, false));
        v.push(key(VK_BACK.0, true));
    }
    for ch in text.chars() {
        if ch == '\n' {
            v.push(key(VK_RETURN.0, false));
            v.push(key(VK_RETURN.0, true));
            continue;
        }
        let mut b = [0u16; 2];
        for u in ch.encode_utf16(&mut b) {
            v.push(unicode(*u, false));
            v.push(unicode(*u, true));
        }
    }
    unsafe {
        SendInput(&v, std::mem::size_of::<INPUT>() as i32);
    }
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

unsafe extern "system" fn proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if code >= 0 && (wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN) {
            let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
            if k.flags.0 & LLKHF_INJECTED.0 == 0 {
                on_key(k.vkCode, k.scanCode);
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }
}

fn on_key(vk: u32, scan: u32) {
    let mut st = STATE.lock().unwrap();
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    if fg != st.fg {
        st.fg = fg;
        st.typed.clear();
        unsafe {
            let _ = PostThreadMessageW(THREAD.load(Ordering::Relaxed), WM_RELOAD, WPARAM(0), LPARAM(0));
        }
    }
    let vkk = VIRTUAL_KEY(vk as u16);
    match vkk {
        VK_BACK => {
            st.typed.pop();
            return;
        }
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_CAPITAL => return,
        _ => {}
    }
    // Atalhos (Ctrl/Alt/Win) e teclas de mover o cursor começam do zero.
    let altgr = down(VK_RMENU) && down(VK_LCONTROL);
    if (!altgr && (down(VK_CONTROL) || down(VK_MENU))) || down(VK_LWIN) || down(VK_RWIN) {
        st.typed.clear();
        return;
    }
    let mut ks = [0u8; 256];
    for (i, v) in [(0x10usize, VK_SHIFT), (0x11, VK_CONTROL), (0x12, VK_MENU), (0xA5, VK_RMENU), (0xA2, VK_LCONTROL)] {
        if down(v) {
            ks[i] = 0x80;
        }
    }
    if unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0 {
        ks[0x14] = 1;
    }
    let mut buf = [0u16; 4];
    let layout = unsafe { GetKeyboardLayout(GetWindowThreadProcessId(HWND(fg as *mut _), None)) };
    // Flag 4: não mexe no estado das teclas mortas (acentos) do programa da frente.
    let n = unsafe { ToUnicodeEx(vk, scan, &ks, &mut buf, 4, Some(layout)) };
    if n <= 0 {
        if n == 0 {
            st.typed.clear();
        }
        return;
    }
    let s = String::from_utf16_lossy(&buf[..n as usize]);
    if s.chars().any(|c| c.is_control()) {
        st.typed.clear();
        return;
    }
    st.typed.push_str(&s);
    if st.typed.chars().count() > MAX {
        let cut = st.typed.char_indices().nth(st.typed.chars().count() - MAX).map(|x| x.0).unwrap_or(0);
        st.typed.drain(..cut);
    }
    let rules = RULES.lock().unwrap();
    if let Some(job) = matches(&st.typed, &rules) {
        st.typed.clear();
        st.pending = Some(job);
        // Digita depois que o Windows entregar esta tecla ao programa.
        let t = THREAD.load(Ordering::Relaxed);
        unsafe {
            let _ = PostThreadMessageW(t, WM_EXPAND, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_and_matching() {
        let r = parse("# comentário\n;oi = Olá!\n;oi2 = Olá de novo\nx = curta demais\n;br = linha\\nlinha");
        assert_eq!(r.len(), 3);
        assert_eq!(matches("bla ;oi2", &r), Some((4, "Olá de novo".into())));
        assert_eq!(matches("bla ;oi", &r), Some((3, "Olá!".into())));
        assert_eq!(matches(";br", &r).unwrap().1, "linha\nlinha");
        assert_eq!(matches("nada", &r), None);
    }
}
