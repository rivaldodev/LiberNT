//! Host Win32 para o navegador rápido. O WebView2 só é criado ao abrir a janela.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    AcceleratorKeyPressedEventHandler, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationCompletedEventHandler,
    NavigationStartingEventHandler, NewWindowRequestedEventHandler, take_pwstr,
};
use webview_windows::Win32::Foundation::{HWND as WebHwnd, RECT as WebRect};
use webview_windows::core::{HSTRING as WebString, PCWSTR as WebStr, PWSTR as WebMutStr};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, GetSysColorBrush, MONITOR_DEFAULTTONEAREST, MonitorFromWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, GetKeyState, SetFocus, VK_CONTROL};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("VitralNTNavegador");
const BACK: usize = 1;
const FORWARD: usize = 2;
const RELOAD: usize = 3;
const GO: usize = 4;
const ADDRESS: usize = 5;
const FOCUS_ADDRESS: usize = 6;
const EM_SETSEL: u32 = 0x00b1;
const EM_LIMITTEXT: u32 = 0x00c5;
const EM_SETCUEBANNER: u32 = 0x1501;

thread_local! {
    static OPEN: RefCell<Option<Rc<Browser>>> = const { RefCell::new(None) };
}

struct Browser {
    hwnd: HWND,
    buttons: [HWND; 4],
    address: HWND,
    status: HWND,
    controller: RefCell<Option<ICoreWebView2Controller>>,
    closed: Cell<bool>,
}

fn current() -> Option<Rc<Browser>> {
    OPEN.with(|open| open.borrow().clone())
}

pub fn is_open() -> bool {
    current().is_some()
}

pub fn is_foreground() -> bool {
    current().is_some_and(|browser| unsafe { GetForegroundWindow() == browser.hwnd })
}

pub fn close() {
    if let Some(browser) = OPEN.with(|open| open.borrow_mut().take()) {
        browser.closed.set(true);
        if let Some(controller) = browser.controller.take() {
            unsafe { let _ = controller.Close(); }
        }
        unsafe {
            let owner = GetWindow(browser.hwnd, GW_OWNER).unwrap_or_default();
            let _ = DestroyWindow(browser.hwnd);
            if !owner.is_invalid() {
                // O WebView2 termina em outros processos; depois disso o app devolve a memória solta.
                SetTimer(Some(owner), crate::app::TIMER_TRIM, 3000, None);
            }
        }
    }
}

pub fn toggle(owner: HWND, prints: bool) -> windows_core::Result<()> {
    if current().is_some() {
        close();
        return Ok(());
    }
    let browser = Rc::new(create(owner, prints)?);
    OPEN.with(|open| *open.borrow_mut() = Some(browser.clone()));
    browser.layout();
    unsafe {
        let _ = ShowWindow(browser.hwnd, SW_SHOW);
        let _ = SetForegroundWindow(browser.hwnd);
        let _ = SetFocus(Some(browser.address));
    }
    browser.start();
    Ok(())
}

fn create(owner: HWND, prints: bool) -> windows_core::Result<Browser> {
    unsafe {
        let module: HINSTANCE = GetModuleHandleW(None)?.into();
        let _ = RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS,
            ..Default::default()
        });
        let foreground = GetForegroundWindow();
        let monitor = MonitorFromWindow(if foreground.is_invalid() { owner } else { foreground }, MONITOR_DEFAULTTONEAREST);
        let work = crate::sys::monitor_info(monitor).rcWork;
        let scale = crate::sys::monitor_scale(monitor);
        let work_w = (work.right - work.left).max(1);
        let work_h = (work.bottom - work.top).max(1);
        let width = (960.0 * scale).round().min(work_w as f32 * 0.9) as i32;
        let height = (680.0 * scale).round().min(work_h as f32 * 0.9) as i32;
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW, CLASS, w!("Navegador rápido — VitralNT"), WS_OVERLAPPEDWINDOW,
            work.left + (work_w - width) / 2, work.top + (work_h - height) / 2, width, height,
            Some(owner), None, Some(module), None,
        )?;
        if !prints {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        let child = |class, title, id, extended, styles| {
            CreateWindowExW(extended, class, title, WS_CHILD | WS_VISIBLE | styles,
                0, 0, 0, 0, Some(hwnd), Some(HMENU(id as *mut _)), Some(module), None)
        };
        let controls = (|| {
            let back = child(w!("BUTTON"), w!("Voltar"), BACK, WINDOW_EX_STYLE(0), WS_TABSTOP)?;
            let forward = child(w!("BUTTON"), w!("Avançar"), FORWARD, WINDOW_EX_STYLE(0), WS_TABSTOP)?;
            let reload = child(w!("BUTTON"), w!("Atualizar"), RELOAD, WINDOW_EX_STYLE(0), WS_TABSTOP)?;
            let go = child(w!("BUTTON"), w!("Abrir"), GO, WINDOW_EX_STYLE(0), WS_TABSTOP)?;
            let address = child(w!("EDIT"), w!(""), ADDRESS, WS_EX_CLIENTEDGE, WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32))?;
            let status = child(w!("STATIC"), w!("Carregando o navegador…"), 0, WINDOW_EX_STYLE(0), WINDOW_STYLE(0))?;
            if !SetWindowSubclass(address, Some(address_proc), 1, hwnd.0 as usize).as_bool() {
                return Err(windows_core::Error::from_thread());
            }
            for button in [back, forward, reload, go] {
                let _ = EnableWindow(button, false);
            }
            let _ = SendMessageW(address, EM_LIMITTEXT, Some(WPARAM(8192)), None);
            let _ = SendMessageW(address, EM_SETCUEBANNER, Some(WPARAM(1)), Some(LPARAM(w!("Digite um endereço, como exemplo.com").0 as isize)));
            Ok(Browser { hwnd, buttons: [back, forward, reload, go], address, status, controller: RefCell::new(None), closed: Cell::new(false) })
        })();
        if controls.is_err() {
            let _ = DestroyWindow(hwnd);
        }
        controls
    }
}

impl Browser {
    fn start(self: &Rc<Self>) {
        let path = vitral_core::paths::data_dir().join("navegador");
        let data_dir = WebString::from(path.as_os_str());
        let weak = Rc::downgrade(self);
        let ready = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, env| {
            let Some(browser) = weak.upgrade().filter(|b| !b.closed.get()) else { return Ok(()) };
            match result.and_then(|()| env.ok_or_else(webview_windows::core::Error::empty)) {
                Ok(env) => browser.create_controller(env),
                Err(error) => browser.failed(error),
            }
            Ok(())
        }));
        if let Err(error) = unsafe { CreateCoreWebView2EnvironmentWithOptions(WebStr::null(), &data_dir, None, &ready) } {
            self.failed(error);
        }
    }

    fn create_controller(self: &Rc<Self>, env: ICoreWebView2Environment) {
        let weak = Rc::downgrade(self);
        let completed = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |result, controller| {
            let Some(browser) = weak.upgrade().filter(|b| !b.closed.get()) else {
                if let Some(controller) = controller {
                    unsafe { let _ = controller.Close(); }
                }
                return Ok(());
            };
            match result.and_then(|()| controller.ok_or_else(webview_windows::core::Error::empty)) {
                Ok(controller) => {
                    if let Err(error) = browser.attach(controller.clone()) {
                        unsafe { let _ = controller.Close(); }
                        browser.failed(error);
                    }
                }
                Err(error) => browser.failed(error),
            }
            Ok(())
        }));
        if let Err(error) = unsafe { env.CreateCoreWebView2Controller(WebHwnd(self.hwnd.0), &completed) } {
            self.failed(error);
        }
    }

    fn attach(self: &Rc<Self>, controller: ICoreWebView2Controller) -> webview_windows::core::Result<()> {
        let weak = Rc::downgrade(self);
        let address = Rc::downgrade(self);
        unsafe {
            let web = controller.CoreWebView2()?;
            let settings = web.Settings()?;
            settings.SetAreHostObjectsAllowed(false)?;
            settings.SetIsWebMessageEnabled(false)?;
            settings.SetAreDevToolsEnabled(false)?;
            let mut token = 0;
            web.add_NavigationStarting(&NavigationStartingEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    let mut value = WebMutStr::null();
                    args.Uri(&mut value)?;
                    let uri = take_pwstr(value);
                    if uri != "about:blank" && !web_url(&uri) {
                        args.SetCancel(true)?;
                    }
                }
                Ok(())
            })), &mut token)?;
            web.add_NewWindowRequested(&NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args { args.SetHandled(true)?; }
                Ok(())
            })), &mut token)?;
            web.add_NavigationCompleted(&NavigationCompletedEventHandler::create(Box::new(move |sender, _| {
                if let (Some(browser), Some(web)) = (address.upgrade().filter(|b| !b.closed.get()), sender) {
                    let mut value = WebMutStr::null();
                    web.Source(&mut value)?;
                    let uri = take_pwstr(value);
                    if web_url(&uri) && GetFocus() != browser.address {
                        let _ = SetWindowTextW(browser.address, &HSTRING::from(uri));
                    }
                }
                Ok(())
            })), &mut token)?;
            controller.add_AcceleratorKeyPressed(&AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                if let (Some(browser), Some(args)) = (weak.upgrade().filter(|b| !b.closed.get()), args) {
                    let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                    let mut key = 0;
                    args.KeyEventKind(&mut kind)?;
                    args.VirtualKey(&mut key)?;
                    if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN {
                        if key == 0x1b {
                            args.SetHandled(true)?;
                            let _ = PostMessageW(Some(browser.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        } else if key == b'L' as u32 && GetKeyState(VK_CONTROL.0 as i32) < 0 {
                            args.SetHandled(true)?;
                            let _ = PostMessageW(Some(browser.hwnd), WM_COMMAND, WPARAM(FOCUS_ADDRESS), LPARAM(0));
                        }
                    }
                }
                Ok(())
            })), &mut token)?;
            let _ = ShowWindow(self.status, SW_HIDE);
            for button in self.buttons {
                let _ = EnableWindow(button, true);
            }
            self.controller.replace(Some(controller));
            self.layout();
            log::info!("navegador rápido: WebView2 pronto");
        }
        Ok(())
    }

    fn failed(&self, error: webview_windows::core::Error) {
        log::warn!("navegador rápido: {error}");
        unsafe {
            let _ = SetWindowTextW(self.status, w!("Não foi possível iniciar o WebView2. Verifique a instalação do Microsoft Edge WebView2 Runtime."));
        }
    }

    fn layout(&self) {
        unsafe {
            let mut r = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut r);
            let scale = |n: i32| n * GetDpiForWindow(self.hwnd).max(96) as i32 / 96;
            let pad = scale(8);
            let height = scale(28);
            let mut left = pad;
            for (button, width) in self.buttons[..3].iter().zip([57, 65, 72]) {
                let width = scale(width);
                let _ = MoveWindow(*button, left, pad, width, height, true);
                left += width + pad;
            }
            let go = scale(56);
            let width = (r.right - left - go - 2 * pad).max(1);
            let _ = MoveWindow(self.address, left, pad, width, height, true);
            let _ = MoveWindow(self.buttons[3], left + width + pad, pad, go, height, true);
            let y = height + pad * 2;
            let _ = MoveWindow(self.status, pad, y + pad, (r.right - pad * 2).max(1), scale(75), true);
            if let Some(controller) = self.controller.borrow().clone() {
                let _ = controller.SetBounds(WebRect { left: 0, top: y, right: r.right, bottom: r.bottom.max(y) });
            }
        }
    }

    fn command(&self, command: usize) {
        if command == FOCUS_ADDRESS {
            unsafe {
                let _ = SetFocus(Some(self.address));
                let _ = SendMessageW(self.address, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
            }
            return;
        }
        let Some(controller) = self.controller.borrow().clone() else { return };
        let result = unsafe {
            let Ok(web) = controller.CoreWebView2() else { return };
            match command {
                BACK => web.GoBack(),
                FORWARD => web.GoForward(),
                RELOAD => web.Reload(),
                GO => {
                    let mut value = [0u16; 8193];
                    let len = GetWindowTextW(self.address, &mut value).max(0) as usize;
                    let value = String::from_utf16_lossy(&value[..len]);
                    let Some(uri) = address_url(&value) else { return };
                    let _ = SetWindowTextW(self.address, &HSTRING::from(&uri));
                    let _ = controller.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                    web.Navigate(&WebString::from(uri))
                }
                _ => return,
            }
        };
        if let Err(error) = result {
            log::debug!("navegador rápido: comando {command}: {error}");
        }
    }
}

fn web_url(value: &str) -> bool {
    value.split_once("://").is_some_and(|(scheme, rest)| {
        (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
            && !rest.is_empty() && !rest.starts_with(['/', '?', '#'])
            && !value.chars().any(|c| c.is_whitespace() || c.is_control() || c == '\\')
    })
}

fn address_url(input: &str) -> Option<String> {
    let value = input.trim();
    if web_url(value) {
        return Some(value.into());
    }
    let host = value.split(['/', ':']).next()?;
    if value.contains("://") || !(host.contains('.') || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let uri = format!("https://{value}");
    web_url(&uri).then_some(uri)
}

#[cfg(test)]
mod tests {
    use super::{address_url, web_url};

    #[test]
    fn address_allows_web_and_local_development() {
        assert_eq!(address_url("  exemplo.com/ajuda  ").as_deref(), Some("https://exemplo.com/ajuda"));
        assert_eq!(address_url("http://127.0.0.1:3000").as_deref(), Some("http://127.0.0.1:3000"));
        assert!(web_url("HTTPS://localhost:3000/pagina"));
        assert!(!web_url("https:///"));
        assert!(!web_url("https://exemplo.com\\caminho"));
        assert!(address_url("file:///C:/dados.txt").is_none());
        assert!(address_url("javascript:alert(1)").is_none());
    }
}

unsafe extern "system" fn address_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, id: usize, owner: usize) -> LRESULT {
    unsafe {
        let owner = HWND(owner as *mut _);
        if msg == WM_KEYDOWN && matches!(wp.0, 0x0d | 0x1b) {
            let (msg, wp) = if wp.0 == 0x0d { (WM_COMMAND, WPARAM(GO)) } else { (WM_CLOSE, WPARAM(0)) };
            let _ = PostMessageW(Some(owner), msg, wp, LPARAM(0));
            return LRESULT(0);
        }
        if msg == WM_CHAR && matches!(wp.0, 0x0d | 0x1b) {
            return LRESULT(0);
        }
        if msg == WM_NCDESTROY {
            let _ = RemoveWindowSubclass(hwnd, Some(address_proc), id);
        }
        DefSubclassProc(hwnd, msg, wp, lp)
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let Some(browser) = current().filter(|b| b.hwnd == hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
        match msg {
            WM_CLOSE => close(),
            WM_SIZE => browser.layout(),
            WM_MOVE => {
                if let Some(controller) = browser.controller.borrow().clone() {
                    let _ = controller.NotifyParentWindowPositionChanged();
                }
            }
            WM_DPICHANGED => {
                let rect = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, SWP_NOZORDER | SWP_NOACTIVATE);
                browser.layout();
            }
            WM_GETMINMAXINFO => {
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                info.ptMinTrackSize = POINT { x: 415 * dpi / 96, y: 220 * dpi / 96 };
            }
            WM_COMMAND => browser.command(wp.0 & 0xffff),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}
