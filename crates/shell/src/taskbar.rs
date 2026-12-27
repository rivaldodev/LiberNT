//! Esconder/devolver a barra de tarefas do Windows.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT, TRUE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, ReleaseMutex, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, SW_HIDE, SW_SHOWNA, ShowWindowAsync,
};
use windows_core::{BOOL, PWSTR, w};

/// Arquivo com o estado da barra antes de o Vitral mexer nela.
pub fn state_file() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("VitralNT").join("barra.txt")
}

/// O que o arquivo de estado guarda.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    /// A barra já estava com "ocultar automaticamente" antes do Vitral.
    pub was_autohide: bool,
}

/// Estado salvo (Some = o Vitral escondeu a barra e ainda não devolveu).
pub fn saved() -> Option<Saved> {
    saved_at(&state_file())
}

fn saved_at(path: &Path) -> Option<Saved> {
    let s = std::fs::read_to_string(path).ok()?;
    let mut was_autohide = None;
    for line in s.lines() {
        if let Some(v) = line.strip_prefix("ocultar_automaticamente_original=") {
            was_autohide = Some(v.trim() == "sim");
        }
    }
    Some(Saved { was_autohide: was_autohide? })
}

fn save_at(path: &Path, s: Saved) -> bool {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = format!(
        "# Estado da barra de tarefas antes do VitralNT esconder (usado para devolver).\nocultar_automaticamente_original={}\n",
        if s.was_autohide { "sim" } else { "não" }
    );
    std::fs::write(path, text).is_ok()
}

/// Serializa `hide()` e `restore()` entre o Vitral e o `vitral-guard` para não intercalar
/// escrita/remoção do `barra.txt` com mudanças em `ABS_AUTOHIDE`.
struct TaskbarLock(HANDLE);

impl TaskbarLock {
    fn acquire() -> Option<Self> {
        unsafe {
            let h = CreateMutexW(None, false, w!("Local\\VitralNTTaskbar")).ok()?;
            let r = WaitForSingleObject(h, 1500);
            if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
                Some(Self(h))
            } else {
                let _ = CloseHandle(h);
                None
            }
        }
    }
}

impl Drop for TaskbarLock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

/// A janela é do Explorer? (o Vitral também cria uma "Shell_TrayWnd" para receber os ícones da bandeja.)
pub fn is_explorer(h: HWND) -> bool {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut buf = [0u16; 512];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        ok && String::from_utf16_lossy(&buf[..n as usize]).to_lowercase().ends_with("\\explorer.exe")
    }
}

/// Pergunta em aberto ao Explorer (hora em ms; 0 = nenhuma) e se a última foi respondida logo.
static ASKED: AtomicU64 = AtomicU64::new(0);
static ANSWERED: AtomicBool = AtomicBool::new(true);
/// Mais que isto para responder "oi" é um Explorer ocupado.
const QUICK_MS: u64 = 250;

unsafe extern "system" fn on_answer(_: HWND, _: u32, _: usize, _: windows::Win32::Foundation::LRESULT) {
    let took = unsafe { GetTickCount64() }.saturating_sub(ASKED.swap(0, Ordering::Relaxed));
    ANSWERED.store(took <= QUICK_MS, Ordering::Relaxed);
}

/// O Explorer está respondendo? Nunca espera por ele: deixa uma pergunta no ar e usa a resposta da
/// anterior (chega sozinha pelas mensagens da thread da tela). Quem conversa com o Explorer a cada
/// segundo (áreas de trabalho, espaço reservado, esconder a barra) confere isto antes, para não
/// travar junto. Só a thread da tela chama.
pub fn explorer_responsive() -> bool {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{IsHungAppWindow, SendMessageCallbackW, WM_NULL};
    let Some(h) = explorer_tray() else { return true };
    unsafe {
        if IsHungAppWindow(h).as_bool() {
            return false;
        }
        let now = GetTickCount64().max(1);
        let asked = ASKED.load(Ordering::Relaxed);
        // Sem resposta há muito tempo (o Explorer reiniciou?): pergunta de novo.
        if asked == 0 || now.saturating_sub(asked) > 10_000 {
            ASKED.store(now, Ordering::Relaxed);
            if SendMessageCallbackW(h, WM_NULL, WPARAM(0), LPARAM(0), Some(on_answer), 0).is_err() {
                ASKED.store(0, Ordering::Relaxed);
            }
            return asked == 0 && ANSWERED.load(Ordering::Relaxed);
        }
        now.saturating_sub(asked) <= QUICK_MS && ANSWERED.load(Ordering::Relaxed)
    }
}

/// A barra principal do Explorer (não a do Vitral).
pub fn explorer_tray() -> Option<HWND> {
    let mut prev: Option<HWND> = None;
    loop {
        let h = unsafe { FindWindowExW(None, prev, w!("Shell_TrayWnd"), None).ok()? };
        if h.is_invalid() {
            return None;
        }
        if is_explorer(h) {
            return Some(h);
        }
        prev = Some(h);
    }
}

/// Todas as janelas da barra do Explorer: a principal e as dos outros monitores.
pub fn tray_windows() -> Vec<HWND> {
    let mut v: Vec<HWND> = explorer_tray().into_iter().collect();
    unsafe {
        unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
            unsafe {
                let mut buf = [0u16; 64];
                let n = GetClassNameW(h, &mut buf);
                if String::from_utf16_lossy(&buf[..n.max(0) as usize]) == "Shell_SecondaryTrayWnd" && is_explorer(h) {
                    (*(lp.0 as *mut Vec<HWND>)).push(h);
                }
                TRUE
            }
        }
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Fala com o Explorer sobre a barra. O Windows entrega isso à primeira janela "Shell_TrayWnd",
/// que pode ser a da bandeja do Vitral: se o Vitral estiver travado, a chamada nunca voltaria.
/// Por isso roda à parte e desiste depois de 3 s (None).
fn appbar(state: Option<u32>) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SetWindowPos,
    };
    // A primeira "Shell_TrayWnd" pode ser a da bandeja do Vitral. Passando por ela, o pedido de
    // "ocultar automaticamente" se perdia: a barra do Windows ficava invisível mas reservando a
    // faixa de baixo da tela (janelas maximizadas e tela cheia paravam antes do fim). Então a
    // nossa sai da frente por um instante e o pedido vai direto ao Explorer.
    let ours = unsafe {
        FindWindowExW(None, None, w!("Shell_TrayWnd"), None).ok().filter(|h| {
            let mut pid = 0u32;
            GetWindowThreadProcessId(*h, Some(&mut pid));
            pid == std::process::id()
        })
    };
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER;
    if let Some(h) = ours {
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
            let _ = SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, flags);
        }
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(appbar_now(state));
    });
    let r = rx.recv_timeout(std::time::Duration::from_secs(3)).ok().flatten();
    if let Some(h) = ours {
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
        }
    }
    r
}

/// O Vitral escondeu a barra, mas ela saiu do "ocultar automaticamente" (o Explorer reiniciou,
/// outro programa mexeu, um pedido se perdeu): liga de novo, para a barra invisível não reservar
/// espaço na tela. Devolve `true` se precisou religar.
pub fn ensure_autohide() -> bool {
    let Some(_lock) = TaskbarLock::acquire() else { return false };
    if saved().is_none() {
        return false;
    }
    match appbar(None) {
        Some(st) if st & ABS_AUTOHIDE == 0 => appbar(Some(st | ABS_AUTOHIDE)).is_some(),
        _ => false,
    }
}

fn appbar_now(state: Option<u32>) -> Option<u32> {
    unsafe {
        let tray = explorer_tray()?;
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: tray,
            rc: RECT::default(),
            ..Default::default()
        };
        match state {
            Some(s) => {
                abd.lParam = LPARAM(s as isize);
                let _ = SHAppBarMessage(ABM_SETSTATE, &mut abd);
                Some(0)
            }
            None => Some(SHAppBarMessage(ABM_GETSTATE, &mut abd) as u32),
        }
    }
}

/// A barra está escondida agora (alguma janela dela invisível)?
pub fn is_hidden() -> bool {
    tray_windows().iter().any(|h| unsafe { !IsWindowVisible(*h).as_bool() })
}

/// Esconde a barra (salva antes o estado original, uma vez só).
/// Devolve `false` se o Explorer ainda não respondeu (nada foi mudado; pode tentar de novo).
pub fn hide() -> bool {
    // Seguro contra corrida: se não obtiver o lock (ex.: restauração em curso), não esconde.
    let Some(_lock) = TaskbarLock::acquire() else { return false };
    if saved().is_none() {
        let Some(st) = appbar(None) else { return false };
        if !save_at(&state_file(), Saved { was_autohide: st & ABS_AUTOHIDE != 0 }) {
            return false;
        }
    }
    // Ocultar automaticamente: a área útil da tela passa a ir até embaixo.
    if let Some(st) = appbar(None) {
        if st & ABS_AUTOHIDE == 0 {
            appbar(Some(st | ABS_AUTOHIDE));
        }
    }
    for h in tray_windows() {
        unsafe {
            let _ = ShowWindowAsync(h, SW_HIDE);
        }
    }
    // Ao ligar o "ocultar automaticamente", o Explorer reabre logo depois as barras dos outros
    // monitores: confere até todas ficarem escondidas em duas olhadas seguidas (no máximo ~1,2 s).
    let mut quiet = 0;
    for _ in 0..12 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if tray_windows().iter().any(|h| unsafe { IsWindowVisible(*h).as_bool() }) {
            quiet = 0;
            rehide_windows();
        } else {
            quiet += 1;
            if quiet == 2 {
                break;
            }
        }
    }
    true
}

/// Só esconde de novo as janelas (o Explorer às vezes as mostra sozinho), sem mexer no estado.
pub fn rehide_windows() {
    for h in tray_windows() {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                let _ = ShowWindowAsync(h, SW_HIDE);
            }
        }
    }
}

/// Devolve a barra exatamente como estava. Seguro chamar várias vezes (e sem ter escondido).
/// Devolve `false` se não deu para falar com o Explorer a tempo (a barra aparece, mas pode
/// continuar no "ocultar automaticamente"); nesse caso o estado salvo fica para tentar de novo.
pub fn restore() -> bool {
    // Mesmo sem o lock, pede que o Explorer mostre a barra. A restauração fica pendente
    // até ser possível alterar o estado salvo sem concorrer com outro processo.
    let lock = TaskbarLock::acquire();
    for h in tray_windows() {
        unsafe {
            let _ = ShowWindowAsync(h, SW_SHOWNA);
        }
    }
    let Some(_lock) = lock else { return false };
    if let Some(s) = saved() {
        let Some(st) = appbar(None) else { return false };
        let want = if s.was_autohide { st | ABS_AUTOHIDE } else { st & !ABS_AUTOHIDE };
        if want != st && appbar(Some(want)).is_none() {
            return false;
        }
        if let Err(e) = std::fs::remove_file(state_file()) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Esconde e devolve a barra de verdade, em todos os monitores (pisca por um instante):
    /// `cargo test -p vitral-shell hides_and_returns -- --ignored`.
    #[test]
    #[ignore]
    fn hides_and_returns_the_real_bar() {
        assert!(saved().is_none(), "o VitralNT está cuidando da barra agora");
        let visible = || tray_windows().iter().filter(|h| unsafe { IsWindowVisible(**h).as_bool() }).count();
        let (total, before) = (tray_windows().len(), appbar(None));
        let wait = || std::thread::sleep(std::time::Duration::from_millis(400));
        for _ in 0..2 {
            let hid = hide();
            wait();
            let left = visible();
            let back = restore();
            wait();
            assert!(hid && back);
            assert_eq!((left, visible()), (0, total));
            assert_eq!(appbar(None), before);
        }
    }

    /// Só pergunta "oi" ao Explorer de verdade: `cargo test -p vitral-shell explorer_answers -- --ignored`.
    #[test]
    #[ignore]
    fn explorer_answers_without_waiting() {
        use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};
        for _ in 0..3 {
            let t = std::time::Instant::now();
            assert!(explorer_responsive());
            assert!(t.elapsed().as_millis() < 100);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while ASKED.load(Ordering::Relaxed) != 0 && std::time::Instant::now() < until {
                let mut m = MSG::default();
                unsafe {
                    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&m);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(ASKED.load(Ordering::Relaxed), 0, "a resposta chegou");
        }
    }

    #[test]
    fn saved_state_preserves_original_autohide_setting() {
        let dir = std::env::temp_dir().join(format!("vitral-taskbar-test-{}", std::process::id()));
        let p = dir.join("barra.txt");
        assert!(save_at(&p, Saved { was_autohide: false }));
        assert_eq!(saved_at(&p), Some(Saved { was_autohide: false }));
        assert!(save_at(&p, Saved { was_autohide: true }));
        assert_eq!(saved_at(&p), Some(Saved { was_autohide: true }));
        let _ = std::fs::remove_file(&p);
        assert_eq!(saved_at(&p), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
