//! Item "Converter com o Vitral" no botão direito do Explorer: só chaves do usuário (HKCU),
//! sem administrador e sem extensão carregada dentro do Explorer. O item chama
//! `vitral.exe --converter "<arquivo>"`, que entrega o arquivo ao Vitral já aberto.
//! No Windows 11 ele aparece em "Mostrar mais opções" (o menu novo exige pacote assinado).

use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW};
use windows_core::{HSTRING, PCWSTR};

const KEYS: [&str; 2] = ["Software\\Classes\\*\\shell\\VitralNTConverter", "Software\\Classes\\Directory\\shell\\VitralNTConverter"];

fn set(key: HKEY, name: Option<&str>, value: &str) -> bool {
    let wide: Vec<u16> = value.encode_utf16().chain(Some(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let name = name.map(HSTRING::from);
    let pname = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    unsafe { RegSetValueExW(key, pname, None, REG_SZ, Some(bytes)).is_ok() }
}

fn create(path: &str) -> Option<HKEY> {
    let mut k = HKEY::default();
    let ok = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), None, None, REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut k, None).is_ok() };
    ok.then_some(k)
}

/// Cria (ou atualiza, se o Vitral mudou de pasta ou de idioma) o item do menu.
pub fn install() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    let label = vitral_core::i18n::tr("Converter com o VitralNT").into_owned();
    let mut ok = true;
    for path in KEYS {
        let Some(k) = create(path) else {
            ok = false;
            continue;
        };
        ok &= set(k, Some("MUIVerb"), &label);
        ok &= set(k, Some("Icon"), &format!("\"{exe}\",0"));
        unsafe {
            let _ = RegCloseKey(k);
        }
        let Some(c) = create(&format!("{path}\\command")) else {
            ok = false;
            continue;
        };
        ok &= set(c, None, &format!("\"{exe}\" --converter \"%1\""));
        unsafe {
            let _ = RegCloseKey(c);
        }
    }
    if !ok {
        log::warn!("conversor: não deu para criar o item do botão direito");
    }
}

/// Tira o item do menu (tudo o que `install` criou).
pub fn remove() {
    for path in KEYS {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(path));
        }
    }
}

/// Item "Vitral" no botão direito de programas e atalhos, com duas opções: pôr nos apps do
/// Vitral (a grade de todos os apps) e fixar no dock. Serve para programas portáteis, que o
/// Windows não lista sozinho.
const APP_KEYS: [&str; 2] = ["Software\\Classes\\exefile\\shell\\VitralNTApps", "Software\\Classes\\lnkfile\\shell\\VitralNTApps"];

pub fn install_apps() {
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    let tr = |t: &str| vitral_core::i18n::tr(t).into_owned();
    let mut ok = true;
    for path in APP_KEYS {
        let Some(k) = create(path) else {
            ok = false;
            continue;
        };
        ok &= set(k, Some("MUIVerb"), "VitralNT");
        ok &= set(k, Some("Icon"), &format!("\"{exe}\",0"));
        // Submenu com as opções abaixo (chaves "shell\\…" dentro desta).
        ok &= set(k, Some("SubCommands"), "");
        unsafe {
            let _ = RegCloseKey(k);
        }
        for (sub, label, icon, arg) in [
            ("1apps", tr("Adicionar aos apps do VitralNT"), "imageres.dll,-1023", "--adicionar-app"),
            ("2dock", tr("Fixar no dock do VitralNT"), "imageres.dll,-5100", "--fixar-dock"),
        ] {
            let Some(s) = create(&format!("{path}\\shell\\{sub}")) else {
                ok = false;
                continue;
            };
            ok &= set(s, Some("MUIVerb"), &label);
            ok &= set(s, Some("Icon"), icon);
            unsafe {
                let _ = RegCloseKey(s);
            }
            let Some(c) = create(&format!("{path}\\shell\\{sub}\\command")) else {
                ok = false;
                continue;
            };
            ok &= set(c, None, &format!("\"{exe}\" {arg} \"%1\""));
            unsafe {
                let _ = RegCloseKey(c);
            }
        }
    }
    if !ok {
        log::warn!("apps: não deu para criar o item do botão direito");
    }
}

pub fn remove_apps() {
    for path in APP_KEYS {
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(path));
        }
    }
}
