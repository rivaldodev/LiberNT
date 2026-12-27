//! "Abrir com o Windows": um valor em `HKCU\...\CurrentVersion\Run` (só do usuário, sem admin).
//!
//! Também respeita a aba "Inicializar" do Gerenciador de Tarefas: se o usuário desativar o
//! Vitral por lá, o Windows grava isso em `StartupApproved\Run` e nós tratamos como desligado.

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows_core::{PCWSTR, w};

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APPROVED: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const NAME: PCWSTR = w!("VitralNT");

/// Comando gravado: o próprio executável, entre aspas, com a marca de início automático.
fn command() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\" --inicio", exe.display()))
}

fn read_run() -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let len = (size as usize / 2).saturating_sub(1);
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Desativado na aba "Inicializar" do Gerenciador de Tarefas?
pub fn blocked_by_task_manager() -> bool {
    if packaged() {
        use windows::ApplicationModel::StartupTaskState;
        return startup_task().and_then(|t| t.State()).is_ok_and(|s| s == StartupTaskState::DisabledByUser);
    }
    let mut buf = [0u8; 12];
    let mut size = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, APPROVED, NAME, RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
    };
    // Primeiro byte par (02, 06) = ativado; ímpar (03, 07) = desativado.
    r == ERROR_SUCCESS && size > 0 && buf[0] & 1 == 1
}

/// Instalado pelo pacote MSIX? (Aí o registro do usuário fica isolado e o início automático
/// vem da tarefa de inicialização declarada no manifesto.)
pub fn packaged() -> bool {
    use windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE;
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
    let mut len = 0u32;
    unsafe { GetCurrentPackageFullName(&mut len, None) != APPMODEL_ERROR_NO_PACKAGE }
}

/// Id da tarefa de inicialização no AppxManifest.xml.
const TASK_ID: &str = "VitralNTInicio";

fn startup_task() -> windows_core::Result<windows::ApplicationModel::StartupTask> {
    use windows::ApplicationModel::StartupTask;
    vitral_media::wait(StartupTask::GetAsync(&windows_core::HSTRING::from(TASK_ID))?, std::time::Duration::from_secs(5))
}

fn task_enabled() -> Option<bool> {
    use windows::ApplicationModel::StartupTaskState;
    let s = startup_task().ok()?.State().ok()?;
    Some(s == StartupTaskState::Enabled || s == StartupTaskState::EnabledByPolicy)
}

/// Liga ou desliga. Ao ligar, também tira o bloqueio do Gerenciador de Tarefas.
pub fn set(on: bool) -> windows_core::Result<()> {
    if packaged() {
        let t = startup_task()?;
        if on {
            // Se a pessoa desativou no Gerenciador de Tarefas, o Windows mantém desativado.
            vitral_media::wait(t.RequestEnableAsync()?, std::time::Duration::from_secs(10))?;
        } else {
            t.Disable()?;
        }
        return Ok(());
    }
    unsafe {
        if on {
            let cmd = command().ok_or_else(|| windows_core::Error::new(windows::Win32::Foundation::E_FAIL, "caminho do programa desconhecido"))?;
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN, NAME, REG_SZ.0, Some(wide.as_ptr().cast()), (wide.len() * 2) as u32).ok()?;
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, APPROVED, NAME);
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME);
            if r != ERROR_SUCCESS && r != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
                r.ok()?;
            }
        }
    }
    Ok(())
}

/// Deixa o registro igual à configuração. Corrige o caminho se o programa mudou de pasta.
pub fn sync(on: bool) {
    if packaged() {
        if task_enabled() == Some(on) {
            return;
        }
    } else {
        let want = if on { command() } else { None };
        if read_run() == want {
            return;
        }
    }
    match set(on) {
        Ok(()) => log::info!("abrir com o Windows: {}", if on { "ligado" } else { "desligado" }),
        Err(e) => log::warn!("não deu para mudar \"abrir com o Windows\": {e}"),
    }
}

