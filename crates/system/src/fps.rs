//! FPS dos jogos pelo ETW (rastreamento de eventos do Windows), a mesma ideia do PresentMon:
//! cada quadro que um programa apresenta (DXGI = DirectX 10/11/12, ou Direct3D 9) gera um
//! evento com o número do processo. Contando os eventos por segundo, temos o FPS.
//!
//! Abrir uma sessão ETW exige administrador **ou** estar no grupo "Usuários de log de
//! desempenho" (S-1-5-32-559). Sem isso, [`FpsMeter::start`] devolve [`FpsError::NeedPermission`].
//! A sessão e a thread só existem enquanto a faixa de FPS está na tela.

use std::collections::HashMap;
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows_core::{GUID, PCWSTR, PWSTR, w};

const SESSION: &str = "VitralNT-FPS";
/// Microsoft-Windows-DXGI: evento 42 = Present começou.
const DXGI: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
/// Microsoft-Windows-D3D9: evento 1 = Present começou.
const D3D9: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);

/// Quadros contados por processo desde a última leitura.
static COUNTS: Mutex<Option<HashMap<u32, u32>>> = Mutex::new(None);

#[derive(Debug)]
pub enum FpsError {
    /// Precisa estar no grupo "Usuários de log de desempenho" (ou ser administrador).
    NeedPermission,
    Busy,
    Other(u32),
}

pub struct FpsMeter {
    handle: CONTROLTRACE_HANDLE,
    thread: Option<JoinHandle<()>>,
    last: Instant,
    _lease: SessionLease,
}

struct SessionLease(HANDLE);

impl SessionLease {
    fn acquire() -> Result<Self, FpsError> {
        // O diagnóstico de terminal e a faixa compartilham o mesmo nome de sessão ETW.
        let mutex = unsafe { CreateMutexW(None, false, w!("Global\\VitralNTFpsEtw")) }
            .map_err(|e| FpsError::Other(e.code().0 as u32))?;
        let wait = unsafe { WaitForSingleObject(mutex, 0) };
        if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
            Ok(Self(mutex))
        } else {
            unsafe { let _ = CloseHandle(mutex); }
            Err(FpsError::Busy)
        }
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Propriedades da sessão com espaço para o nome logo depois (como o Windows pede).
fn properties() -> Vec<u64> {
    let name_bytes = (SESSION.len() + 1) * 2;
    let size = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() + name_bytes;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let p = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*p).Wnode.BufferSize = size as u32;
        (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*p).Wnode.ClientContext = 1;
        (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        (*p).BufferSize = 64;
        (*p).MinimumBuffers = 4;
        (*p).MaximumBuffers = 16;
        (*p).FlushTimer = 1;
        (*p).LoggerNameOffset = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    }
    buf
}

fn stop_session() {
    let name = wide(SESSION);
    let mut props = properties();
    unsafe {
        let _ = ControlTraceW(CONTROLTRACE_HANDLE { Value: 0 }, PCWSTR(name.as_ptr()), props.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
    }
}

unsafe extern "system" fn on_event(r: *mut EVENT_RECORD) {
    let h = unsafe { &(*r).EventHeader };
    let id = h.EventDescriptor.Id;
    if (h.ProviderId == DXGI && id == 42) || (h.ProviderId == D3D9 && id == 1) {
        if let Ok(mut m) = COUNTS.lock() {
            *m.get_or_insert_with(HashMap::new).entry(h.ProcessId).or_insert(0) += 1;
        }
    }
}

/// O Windows deixa este usuário medir FPS agora? (administrador com elevação ou
/// membro do grupo "Usuários de log de desempenho" já valendo nesta sessão do Windows).
pub fn allowed() -> bool {
    use windows::Win32::Security::{AllocateAndInitializeSid, CheckTokenMembership, FreeSid, PSID, SECURITY_NT_AUTHORITY};
    use windows::Win32::UI::Shell::IsUserAnAdmin;
    if unsafe { IsUserAnAdmin() }.as_bool() {
        return true;
    }
    let mut sid = PSID::default();
    // S-1-5-32-559 = BUILTIN\Performance Log Users.
    if unsafe { AllocateAndInitializeSid(&SECURITY_NT_AUTHORITY, 2, 32, 559, 0, 0, 0, 0, 0, 0, &mut sid) }.is_err() {
        return false;
    }
    let mut member = windows_core::BOOL(0);
    let ok = unsafe { CheckTokenMembership(None, sid, &mut member) }.is_ok();
    unsafe {
        FreeSid(sid);
    }
    ok && member.as_bool()
}

/// Pede ao Windows (com a tela de confirmação de administrador) para pôr este usuário no
/// grupo "Usuários de log de desempenho". Vale depois de sair e entrar de novo no Windows.
pub fn request_permission() -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    let cmd = "-NoProfile -Command \"Add-LocalGroupMember -SID 'S-1-5-32-559' -Member ([Security.Principal.WindowsIdentity]::GetCurrent().User) -ErrorAction SilentlyContinue\"";
    let args: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
    let r = unsafe { ShellExecuteW(None, w!("runas"), w!("powershell.exe"), PCWSTR(args.as_ptr()), PCWSTR::null(), SW_HIDE) };
    r.0 as isize > 32
}

impl FpsMeter {
    pub fn start() -> Result<Self, FpsError> {
        let lease = SessionLease::acquire()?;
        let name = wide(SESSION);
        let mut handle = CONTROLTRACE_HANDLE::default();
        let mut props = properties();
        let mut err = unsafe { StartTraceW(&mut handle, PCWSTR(name.as_ptr()), props.as_mut_ptr() as *mut _) };
        if err == ERROR_ALREADY_EXISTS {
            // Sobrou de uma execução anterior que caiu: fecha e abre de novo.
            stop_session();
            let mut props = properties();
            err = unsafe { StartTraceW(&mut handle, PCWSTR(name.as_ptr()), props.as_mut_ptr() as *mut _) };
        }
        if err == ERROR_ACCESS_DENIED {
            return Err(FpsError::NeedPermission);
        }
        if err != WIN32_ERROR(0) {
            return Err(FpsError::Other(err.0));
        }
        let mut enabled = false;
        let mut last_error = WIN32_ERROR(0);
        for guid in [DXGI, D3D9] {
            let e = unsafe { EnableTraceEx2(handle, &guid, EVENT_CONTROL_CODE_ENABLE_PROVIDER.0, 4, u64::MAX, 0, 0, None) };
            if e != WIN32_ERROR(0) {
                log::warn!("fps: provedor {guid:?} não ligou ({})", e.0);
                last_error = e;
            } else {
                enabled = true;
            }
        }
        if !enabled {
            stop_session();
            return Err(if last_error == ERROR_ACCESS_DENIED { FpsError::NeedPermission } else { FpsError::Other(last_error.0) });
        }
        let mut name = wide(SESSION);
        let mut logfile = EVENT_TRACE_LOGFILEW { LoggerName: PWSTR(name.as_mut_ptr()), ..Default::default() };
        logfile.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(on_event);
        let trace = unsafe { OpenTraceW(&mut logfile) };
        if trace.Value == u64::MAX {
            let error = unsafe { windows::Win32::Foundation::GetLastError() };
            stop_session();
            return Err(if error == ERROR_ACCESS_DENIED { FpsError::NeedPermission } else { FpsError::Other(error.0) });
        }
        if let Ok(mut m) = COUNTS.lock() {
            *m = Some(HashMap::new());
        }
        let thread = std::thread::Builder::new().name("fps-etw".into()).stack_size(128 * 1024).spawn(move || {
            // Fica aqui até a sessão ser parada.
            let _ = unsafe { ProcessTrace(&[trace], None, None) };
            let _ = unsafe { CloseTrace(trace) };
        });
        let thread = match thread {
            Ok(t) => Some(t),
            Err(_) => {
                unsafe { let _ = CloseTrace(trace); }
                stop_session();
                return Err(FpsError::Other(0));
            }
        };
        log::info!("fps: medindo pelo ETW");
        Ok(Self { handle, thread, last: Instant::now(), _lease: lease })
    }

    /// Quadros por segundo do processo `pid` desde a última leitura (zera a contagem de todos).
    pub fn sample(&mut self, pid: u32) -> Option<f32> {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            return None;
        }
        let dt = self.last.elapsed().as_secs_f32().max(0.05);
        self.last = Instant::now();
        let n = COUNTS.lock().ok().and_then(|mut m| {
            let m = m.as_mut()?;
            let n = m.get(&pid).copied();
            m.clear();
            n
        });
        n.map(|frames| frames as f32 / dt)
    }
}

impl Drop for FpsMeter {
    fn drop(&mut self) {
        let name = wide(SESSION);
        let mut props = properties();
        unsafe {
            let _ = ControlTraceW(self.handle, PCWSTR(name.as_ptr()), props.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Ok(mut m) = COUNTS.lock() {
            *m = None;
        }
        log::info!("fps: medição parada");
    }
}
