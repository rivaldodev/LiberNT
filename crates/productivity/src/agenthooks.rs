//! Liga os avisos do Claude Code na ilha com um clique: junta três "hooks" no
//! `%USERPROFILE%\.claude\settings.json`, sem apagar o que já existe lá.
//! Antes de mudar, guarda uma cópia em `settings.json.antes-do-vitral`.

use std::path::PathBuf;

use crate::json::{self, Value};

/// Marca que identifica os nossos comandos (para não duplicar e para poder tirar).
const MARK: &str = "--agente \"Claude Code\"";

fn settings_path() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("USERPROFILE")?).join(".claude").join("settings.json"))
}

/// O Claude Code está instalado (existe a pasta `.claude`)?
pub fn claude_present() -> bool {
    settings_path().and_then(|p| p.parent().map(|d| d.is_dir())).unwrap_or(false)
}

/// Os avisos já estão ligados?
pub fn claude_installed() -> bool {
    settings_path().and_then(|p| std::fs::read_to_string(p).ok()).is_some_and(|t| t.contains(MARK))
}

fn hook_cmd(exe: &str, rest: &str) -> String {
    format!("\"{}\" {MARK} {rest}", exe.replace('\\', "/"))
}

/// Junta (ou tira, com `on = false`) os avisos. `exe` = caminho do vitral.exe.
pub fn set_claude(exe: &str, on: bool) -> Result<(), String> {
    let p = settings_path().ok_or("pasta do usuário não encontrada")?;
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let mut root = if text.trim().is_empty() {
        Value::Obj(Vec::new())
    } else {
        json::parse(&text).ok_or("o settings.json do Claude Code não é um JSON válido; não mexi nele")?
    };
    let updated = apply(&mut root, exe, on)?;
    if !updated {
        return Ok(());
    }
    if !text.is_empty() {
        let bak = p.with_file_name("settings.json.antes-do-vitral");
        if !bak.exists() {
            std::fs::write(&bak, &text).map_err(|e| format!("não deu para guardar a cópia: {e}"))?;
        }
    }
    let tmp = p.with_file_name("settings.json.vitral-tmp");
    std::fs::write(&tmp, json::to_pretty(&root)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}

/// Muda a árvore. Devolve se algo mudou.
pub fn apply(root: &mut Value, exe: &str, on: bool) -> Result<bool, String> {
    let Value::Obj(top) = root else { return Err("formato inesperado no settings.json".into()) };
    if !top.iter().any(|(k, _)| k == "hooks") {
        if !on {
            return Ok(false);
        }
        top.push(("hooks".into(), Value::Obj(Vec::new())));
    }
    let Some((_, Value::Obj(hooks))) = top.iter_mut().find(|(k, _)| k == "hooks") else {
        return Err("\"hooks\" com formato inesperado".into());
    };
    let ours = |v: &Value| -> bool {
        v.get("hooks").map(|h| h.arr().iter().any(|c| c.get("command").and_then(|s| s.str()).is_some_and(|s| s.contains(MARK)))).unwrap_or(false)
    };
    let mut changed = false;
    // Tira os nossos (também serve para atualizar o caminho do exe).
    for (_, list) in hooks.iter_mut() {
        if let Value::Arr(a) = list {
            let n = a.len();
            a.retain(|x| !ours(x));
            changed |= a.len() != n;
        }
    }
    hooks.retain(|(_, v)| !matches!(v, Value::Arr(a) if a.is_empty()));
    if on {
        for (event, rest) in [
            ("UserPromptSubmit", "trabalhando"),
            ("Notification", "aguardando \"precisa de você\""),
            ("Stop", "pronto \"terminou\""),
        ] {
            let entry = Value::Obj(vec![(
                "hooks".into(),
                Value::Arr(vec![Value::Obj(vec![
                    ("type".into(), Value::Str("command".into())),
                    ("command".into(), Value::Str(hook_cmd(exe, rest))),
                ])]),
            )]);
            match hooks.iter_mut().find(|(k, _)| k == event) {
                Some((_, Value::Arr(a))) => a.push(entry),
                Some(_) => return Err(format!("\"{event}\" com formato inesperado")),
                None => hooks.push((event.into(), Value::Arr(vec![entry]))),
            }
        }
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_existing_and_toggles() {
        let mut v = json::parse(r#"{"model":"x","hooks":{"Stop":[{"hooks":[{"type":"command","command":"beep"}]}]}}"#).unwrap();
        assert!(apply(&mut v, "C:\\v\\vitralnt.exe", true).unwrap());
        let s = json::to_pretty(&v);
        assert!(s.contains("beep") && s.contains("\\\"C:/v/vitralnt.exe\\\" --agente"));
        assert_eq!(v.get("hooks").unwrap().get("Stop").unwrap().arr().len(), 2);
        // Ligar de novo não duplica.
        apply(&mut v, "C:\\v\\vitralnt.exe", true).unwrap();
        assert_eq!(v.get("hooks").unwrap().get("Stop").unwrap().arr().len(), 2);
        // Desligar tira só os nossos.
        apply(&mut v, "C:\\v\\vitralnt.exe", false).unwrap();
        let s = json::to_pretty(&v);
        assert!(s.contains("beep") && !s.contains("--agente") && !s.contains("UserPromptSubmit"));
        assert_eq!(v.get("model").unwrap().str(), Some("x"));
    }
}
