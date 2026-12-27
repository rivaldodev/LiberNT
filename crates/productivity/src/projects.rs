//! Projetos recentes: pastas usadas no Claude Code, no Codex e nos editores (VS Code e parecidos).
//! Só lê arquivos locais.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::json;

#[derive(Clone, Debug, PartialEq)]
pub struct Project {
    pub path: PathBuf,
    pub name: String,
    /// Último uso conhecido (segundos desde 1970).
    pub used: i64,
    /// Ramo do git (lido de `.git/HEAD`).
    pub branch: Option<String>,
}

fn secs(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn mtime(p: &Path) -> i64 {
    std::fs::metadata(p).and_then(|m| m.modified()).map(secs).unwrap_or(0)
}

/// Nome da pasta como o Claude Code guarda em `~/.claude/projects` (tudo que não é letra/número vira "-").
fn claude_key(p: &str) -> String {
    p.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// `file:///c%3A/Users/x/proj` → `c:/Users/x/proj`.
fn from_file_uri(u: &str) -> Option<String> {
    let rest = u.strip_prefix("file:///")?;
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

pub fn branch(dir: &Path) -> Option<String> {
    let head = std::fs::read_to_string(dir.join(".git").join("HEAD")).ok()?;
    let h = head.trim();
    Some(match h.strip_prefix("ref: refs/heads/") {
        Some(b) => b.to_string(),
        None => h.chars().take(7).collect(),
    })
}

/// Junta tudo, sem repetir, do mais recente para o mais antigo.
pub fn recent(max: usize) -> Vec<Project> {
    let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from) else { return Vec::new() };
    let mut found: Vec<(String, i64)> = Vec::new();
    // Claude Code: ~/.claude.json lista as pastas; a data vem da pasta de conversas dela.
    if let Some(v) = std::fs::read_to_string(home.join(".claude.json")).ok().and_then(|t| json::parse(&t)) {
        if let Some(json::Value::Obj(ps)) = v.get("projects") {
            for (p, _) in ps {
                let used = mtime(&home.join(".claude").join("projects").join(claude_key(p)));
                found.push((p.clone(), used));
            }
        }
    }
    // Codex: a primeira linha de cada sessão diz em que pasta foi ("cwd").
    let sessions = home.join(".codex").join("sessions");
    for f in crate::aiusage::newest_files(&sessions, 40) {
        let Some(first) = std::fs::read_to_string(&f).ok().and_then(|t| t.lines().next().map(str::to_string)) else { continue };
        if let Some(cwd) = json::parse(&first).and_then(|v| v.get("payload").and_then(|p| p.get("cwd")).and_then(|c| c.str()).map(str::to_string)) {
            found.push((cwd, mtime(&f)));
        }
    }
    // Editores parecidos com o VS Code.
    if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
        for ed in ["Code", "Cursor", "Windsurf", "Antigravity", "VSCodium"] {
            let st = appdata.join(ed).join("User").join("globalStorage").join("storage.json");
            let Some(v) = std::fs::read_to_string(&st).ok().and_then(|t| json::parse(&t)) else { continue };
            let when = mtime(&st);
            if let Some(json::Value::Obj(ws)) = v.get("profileAssociations").and_then(|p| p.get("workspaces")) {
                for (u, _) in ws {
                    if let Some(p) = from_file_uri(u) {
                        found.push((p, when - 1));
                    }
                }
            }
            for f in v.get("backupWorkspaces").and_then(|b| b.get("folders")).map(|f| f.arr()).unwrap_or(&[]) {
                if let Some(p) = f.get("folderUri").and_then(|u| u.str()).and_then(from_file_uri) {
                    found.push((p, when));
                }
            }
        }
    }
    found.sort_by(|a, b| b.1.cmp(&a.1));
    let mut out: Vec<Project> = Vec::new();
    for (p, used) in found {
        let path = PathBuf::from(p.replace('/', "\\"));
        let key = path.to_string_lossy().to_lowercase();
        // Pastas temporárias de apps e a pasta do usuário inteira não são projetos.
        if key.contains("\\appdata\\") || key.contains("\\temp\\") || path == home || !path.is_dir() {
            continue;
        }
        if out.iter().any(|o| o.path.to_string_lossy().to_lowercase() == key) {
            continue;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| key.clone());
        let branch = branch(&path);
        out.push(Project { path, name, used, branch });
        if out.len() >= max {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn helpers() {
        assert_eq!(claude_key("C:/Users/Thiago Oliveira/Documents/VitralNT"), "C--Users-Thiago-Oliveira-Documents-VitralNT");
        assert_eq!(from_file_uri("file:///c%3A/Users/x/meu%20proj").as_deref(), Some("c:/Users/x/meu proj"));
    }
}
