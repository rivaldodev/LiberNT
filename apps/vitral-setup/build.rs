//! Embute o ícone e as informações de versão no vitral.exe com o rc.exe do Windows SDK
//! (sem dependências). Sem o SDK, o exe sai sem ícone e o build continua.

use std::path::{Path, PathBuf};
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RC_EXE") {
        return Some(PathBuf::from(p));
    }
    let root = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(root).ok()?.flatten().map(|e| e.path()).filter(|p| p.join("x64").join("rc.exe").exists()).collect();
    versions.sort();
    versions.pop().map(|v| v.join("x64").join("rc.exe"))
}

fn main() {
    payload();
    println!("cargo:rerun-if-changed=setup.rc");
    println!("cargo:rerun-if-changed=setup.manifest");
    println!("cargo:rerun-if-changed=../../packaging/icone/vitralnt.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe não encontrado: o instalador vai sair sem ícone");
        return;
    };
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("setup.res");
    let v = |k: &str| std::env::var(k).unwrap_or_else(|_| "0".into());
    let (ma, mi, pa) = (v("CARGO_PKG_VERSION_MAJOR"), v("CARGO_PKG_VERSION_MINOR"), v("CARGO_PKG_VERSION_PATCH"));
    let status = Command::new(&rc)
        .args(["/nologo", &format!("/dVER_MAJOR={ma}"), &format!("/dVER_MINOR={mi}"), &format!("/dVER_PATCH={pa}")])
        .arg(format!("/dVER_STR=\"{ma}.{mi}.{pa}\""))
        .arg("/fo")
        .arg(&out)
        .arg("setup.rc")
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("cargo:rustc-link-arg-bins={}", out.display());
            println!("cargo:rustc-link-arg-bins=/MANIFEST:NO");
        }
        _ => println!("cargo:warning=rc.exe falhou: o instalador vai sair sem ícone"),
    }
}

/// Os programas que o instalador leva dentro (já compilados em release).
fn payload() {
    let dir = std::env::var("VITRAL_PAYLOAD").map(PathBuf::from).unwrap_or_else(|_| {
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("..").join("..").join("target").join("release")
    });
    let dir = dir.canonicalize().unwrap_or(dir);
    for f in ["vitralnt.exe", "vitralnt-guard.exe"] {
        let p = dir.join(f);
        println!("cargo:rerun-if-changed={}", p.display());
        if !p.exists() {
            panic!("falta {} : rode antes `cargo build --release` (ou scripts\\montar-instalador.ps1)", p.display());
        }
    }
    println!("cargo:rerun-if-env-changed=VITRAL_PAYLOAD");
    println!("cargo:rustc-env=VITRAL_PAYLOAD_DIR={}", dir.display().to_string().trim_start_matches(r"\\?\"));
}
