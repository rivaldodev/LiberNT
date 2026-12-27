//! Luz noturna do Vitral: deixa as cores da tela mais quentes (menos azul) ajustando a
//! "rampa de gama" de cada monitor, o mesmo recurso que os programas de calibração usam.
//!
//! Nada fica gravado no Windows: a rampa volta ao normal ao desligar, ao fechar o Vitral e,
//! se o Vitral cair, pelo vigia (o arquivo `luz_noturna.txt` avisa que há rampa aplicada).
//! O Windows limita o quanto a rampa pode mudar; se recusar, tentamos um tom mais suave.

use std::path::PathBuf;
use std::sync::Mutex;

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateDCW, DeleteDC, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows_core::{BOOL, PCWSTR};

#[link(name = "gdi32")]
unsafe extern "system" {
    fn SetDeviceGammaRamp(hdc: HDC, ramp: *const core::ffi::c_void) -> BOOL;
}

/// Arquivo que marca "a tela está com a luz noturna aplicada" (o vigia limpa se o Vitral cair).
pub fn flag_file() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("VitralNT").join("luz_noturna.txt")
}

/// Multiplicadores (vermelho, verde, azul) de uma temperatura de cor em kelvin.
/// Aproximação da curva do corpo negro entre 1000 K e 6500 K (6500 K = branco neutro).
pub fn kelvin_rgb(k: f32) -> (f32, f32, f32) {
    let t = k.clamp(1000.0, 6500.0) / 100.0;
    let r = 1.0f32;
    let g = (0.390_081_58 * t.ln() - 0.631_841_4).clamp(0.0, 1.0);
    let b = if t <= 19.0 { 0.0 } else { (0.543_206_8 * (t - 10.0).ln() - 1.196_254_1).clamp(0.0, 1.0) };
    // Normaliza para 6500 K virar exatamente (1, 1, 1).
    let g65 = 0.390_081_58 * 65f32.ln() - 0.631_841_4;
    let b65 = 0.543_206_8 * 55f32.ln() - 1.196_254_1;
    (r, (g / g65).min(1.0), (b / b65).min(1.0))
}

/// Temperatura para uma força de 0 (desligada) a 1 (a mais quente que oferecemos).
pub fn kelvin_for(strength: f32, warmest: f32) -> f32 {
    6500.0 - (6500.0 - warmest) * strength.clamp(0.0, 1.0)
}

fn ramp(mul: (f32, f32, f32)) -> [[u16; 256]; 3] {
    let mut r = [[0u16; 256]; 3];
    for i in 0..256 {
        let v = i as f32 * 257.0;
        r[0][i] = (v * mul.0).round().clamp(0.0, 65535.0) as u16;
        r[1][i] = (v * mul.1).round().clamp(0.0, 65535.0) as u16;
        r[2][i] = (v * mul.2).round().clamp(0.0, 65535.0) as u16;
    }
    r
}

fn monitor_devices() -> Vec<Vec<u16>> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        unsafe {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(m, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
                let n = info.szDevice.iter().position(|c| *c == 0).unwrap_or(info.szDevice.len());
                let mut name = info.szDevice[..n].to_vec();
                name.push(0);
                (*(lp.0 as *mut Vec<Vec<u16>>)).push(name);
            }
            BOOL(1)
        }
    }
    let mut v: Vec<Vec<u16>> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Aplica a rampa num monitor. Falso se o Windows (ou o driver) recusou.
fn set_on(device: &[u16], mul: (f32, f32, f32)) -> bool {
    unsafe {
        let dc = CreateDCW(PCWSTR(device.as_ptr()), PCWSTR(device.as_ptr()), PCWSTR::null(), None);
        if dc.is_invalid() {
            return false;
        }
        let r = ramp(mul);
        let ok = SetDeviceGammaRamp(dc, r.as_ptr() as *const _).as_bool();
        let _ = DeleteDC(dc);
        ok
    }
}

/// Até quanto (por monitor) o Windows aceitou na última vez: começa no máximo pedido.
static LIMIT: Mutex<Vec<(Vec<u16>, f32)>> = Mutex::new(Vec::new());

/// Aplica a força (0 = cores normais) em todos os monitores. Devolve a força aplicada de fato
/// no monitor mais limitado (o Windows pode recusar tons muito quentes em alguns monitores).
pub fn apply(strength: f32, warmest: f32) -> f32 {
    let strength = strength.clamp(0.0, 1.0);
    let mut applied = strength;
    let mut limits = LIMIT.lock().unwrap_or_else(|e| e.into_inner());
    for dev in monitor_devices() {
        let cap = limits.iter().find(|(d, _)| *d == dev).map(|(_, c)| *c).unwrap_or(1.0);
        let mut s = strength.min(cap);
        loop {
            if set_on(&dev, kelvin_rgb(kelvin_for(s, warmest))) {
                break;
            }
            // Recusado: tenta um tom mais suave (e lembra o limite deste monitor).
            if s <= 0.02 {
                s = 0.0;
                break;
            }
            s = (s - 0.1).max(0.0);
            match limits.iter_mut().find(|(d, _)| *d == dev) {
                Some(e) => e.1 = s,
                None => limits.push((dev.clone(), s)),
            }
        }
        applied = applied.min(s);
    }
    let flag = flag_file();
    if strength > 0.0 {
        if !flag.exists() {
            if let Some(d) = flag.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(&flag, "# A luz noturna do VitralNT está aplicada (o vigia devolve as cores normais se o VitralNT fechar).\n");
        }
    } else {
        let _ = std::fs::remove_file(&flag);
    }
    applied
}

/// Cores normais em todos os monitores (seguro chamar sempre).
pub fn reset() {
    for dev in monitor_devices() {
        set_on(&dev, (1.0, 1.0, 1.0));
    }
    let _ = std::fs::remove_file(flag_file());
}

/// Usado pelo vigia: só mexe na tela se o Vitral tinha deixado a luz noturna aplicada.
pub fn reset_if_flagged() -> bool {
    if flag_file().exists() {
        reset();
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_at_6500() {
        let (r, g, b) = kelvin_rgb(6500.0);
        assert!((r - 1.0).abs() < 0.01 && (g - 1.0).abs() < 0.01 && (b - 1.0).abs() < 0.01, "{r} {g} {b}");
    }

    #[test]
    fn warmer_means_less_blue() {
        let (_, g1, b1) = kelvin_rgb(5000.0);
        let (_, g2, b2) = kelvin_rgb(3400.0);
        assert!(b2 < b1 && g2 < g1 && b2 > 0.2);
        assert_eq!(kelvin_for(0.0, 3400.0), 6500.0);
        assert_eq!(kelvin_for(1.0, 3400.0), 3400.0);
    }
}

#[cfg(test)]
mod live {
    /// Teste manual: deixa a tela quente por 1 s em cada força e volta ao normal.
    #[test]
    #[ignore]
    fn apply_and_reset() {
        for w in [4600.0, 3900.0, 3300.0] {
            let got = super::apply(1.0, w);
            println!("{w} K: força aplicada {got:.2}");
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
        super::reset();
        assert!(!super::flag_file().exists());
    }
}
