//! Configurações do usuário em `%APPDATA%\Vitral\config.ini` (linhas `chave = valor`).
//!
//! Cada gravação guarda a versão anterior em `config.ini.bak` e troca o arquivo de uma vez só
//! (ver `safefile`). Se mesmo assim ele aparecer vazio ou estragado, vale a cópia mais nova.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};

pub struct Settings {
    path: PathBuf,
    map: BTreeMap<String, String>,
    /// O arquivo estava estragado e estas vieram desta cópia.
    recovered: Option<PathBuf>,
}

/// Gravação esperando a vez na thread de disco: (arquivo, texto) e se ela está trabalhando.
static QUEUE: Mutex<(Option<(PathBuf, String)>, bool)> = Mutex::new((None, false));
static IDLE: Condvar = Condvar::new();

/// Espera a última gravação chegar ao disco (antes de sair ou de ler o arquivo de novo).
pub fn flush() {
    let mut q = QUEUE.lock().unwrap();
    while q.0.is_some() || q.1 {
        q = IDLE.wait(q).unwrap();
    }
}

/// Texto com pelo menos uma configuração.
fn usable(path: &Path) -> Option<BTreeMap<String, String>> {
    let map = parse(&crate::safefile::read_text(path)?);
    (!map.is_empty()).then_some(map)
}

/// As cópias, da melhor para a pior: a gravação anterior e as diárias (da mais nova para a mais velha).
fn copies(path: &Path) -> Vec<PathBuf> {
    let mut daily: Vec<PathBuf> = path
        .parent()
        .and_then(|d| std::fs::read_dir(d.join("backup")).ok())
        .map(|r| r.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "ini")).collect())
        .unwrap_or_default();
    daily.sort();
    daily.reverse();
    daily.insert(0, path.with_extension("ini.bak"));
    daily
}

fn write(path: &Path, text: &str) -> std::io::Result<()> {
    // Só guarda como cópia o que está inteiro: um arquivo estragado não apaga a cópia boa.
    if usable(path).is_some() {
        let _ = std::fs::copy(path, path.with_extension("ini.bak"));
    }
    crate::safefile::write(path, text)
}

impl Settings {
    pub fn load() -> Self {
        Self::load_from(crate::paths::data_dir().join("config.ini"))
    }

    pub fn load_from(path: PathBuf) -> Self {
        flush();
        if let Some(map) = usable(&path) {
            return Self { path, map, recovered: None };
        }
        for c in copies(&path) {
            if let Some(map) = usable(&c) {
                return Self { path, map, recovered: Some(c) };
            }
        }
        Self { path, map: BTreeMap::new(), recovered: None }
    }

    /// De qual cópia vieram, quando o arquivo principal estava estragado ou sumiu (avisa uma vez).
    pub fn take_recovered(&mut self) -> Option<PathBuf> {
        self.recovered.take()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(|s| s.as_str())
    }

    pub fn get_bool(&self, key: &str, default: bool) -> bool {
        match self.get(key).map(|v| v.to_ascii_lowercase()) {
            Some(v) if matches!(v.as_str(), "sim" | "true" | "1" | "ligado") => true,
            Some(v) if matches!(v.as_str(), "não" | "nao" | "false" | "0" | "desligado") => false,
            _ => default,
        }
    }

    pub fn set(&mut self, key: &str, value: &str) {
        self.map.insert(key.to_string(), value.to_string());
    }

    pub fn set_bool(&mut self, key: &str, v: bool) {
        self.set(key, if v { "sim" } else { "não" });
    }

    /// Grava já e espera o disco.
    pub fn save(&self) -> std::io::Result<()> {
        flush();
        write(&self.path, &self.text())
    }

    /// Grava fora da thread de quem chamou (o disco pode demorar e a tela não pode esperar).
    /// Várias seguidas viram uma só, com o texto mais novo.
    pub fn save_later(&self) {
        let mut q = QUEUE.lock().unwrap();
        let older = q.0.replace((self.path.clone(), self.text()));
        if let Some((p, t)) = older.filter(|o| o.0 != self.path) {
            let _ = write(&p, &t);
        }
        if q.1 {
            return;
        }
        q.1 = true;
        drop(q);
        let work = || loop {
            let next = {
                let mut q = QUEUE.lock().unwrap();
                let n = q.0.take();
                if n.is_none() {
                    q.1 = false;
                    IDLE.notify_all();
                }
                n
            };
            let Some((p, t)) = next else { return };
            if let Err(e) = write(&p, &t) {
                log::warn!("não deu para salvar as configurações: {e}");
            }
        };
        if std::thread::Builder::new().stack_size(128 * 1024).spawn(work).is_err() {
            work();
        }
    }

    fn text(&self) -> String {
        let mut text = String::from("# Configurações do VitralNT. Pode editar com o Bloco de Notas.\n");
        for (k, v) in &self.map {
            text.push_str(&format!("{k} = {v}\n"));
        }
        text
    }
}

fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_backup() {
        let dir = std::env::temp_dir().join(format!("vitral-cfg-{}", std::process::id()));
        let p = dir.join("config.ini");
        let mut s = Settings::load_from(p.clone());
        assert!(s.get_bool("letras", true));
        s.set_bool("letras", false);
        s.set("qualidade", "Alto");
        s.save().unwrap();
        s.set("qualidade", "Baixo");
        s.save().unwrap();
        let r = Settings::load_from(p.clone());
        assert!(!r.get_bool("letras", true));
        assert_eq!(r.get("qualidade"), Some("Baixo"));
        let bak = Settings::load_from(p.with_extension("ini.bak"));
        assert_eq!(bak.get("qualidade"), Some("Alto"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn damaged_file_uses_the_best_copy() {
        let dir = std::env::temp_dir().join(format!("vitral-cfg-ruim-{}", std::process::id()));
        let p = dir.join("config.ini");
        let mut s = Settings::load_from(p.clone());
        assert!(s.take_recovered().is_none());
        s.set("tema", "vidro");
        s.save().unwrap();
        s.set("tema", "preto");
        s.save().unwrap();
        // A luz caiu no meio da gravação: arquivo cheio de zeros.
        std::fs::write(&p, [0u8; 512]).unwrap();
        let mut r = Settings::load_from(p.clone());
        assert_eq!(r.get("tema"), Some("vidro"));
        assert_eq!(r.take_recovered(), Some(p.with_extension("ini.bak")));
        // Salvar por cima do estragado não pode estragar a cópia boa.
        r.save().unwrap();
        assert_eq!(Settings::load_from(p.with_extension("ini.bak")).get("tema"), Some("vidro"));
        // Sem o .bak, vale a cópia diária mais nova que esteja inteira.
        std::fs::create_dir_all(dir.join("backup")).unwrap();
        std::fs::write(dir.join("backup").join("config-2026-12-20.ini"), "tema = suave\n").unwrap();
        std::fs::write(dir.join("backup").join("config-2026-12-21.ini"), "").unwrap();
        std::fs::write(&p, "").unwrap();
        std::fs::remove_file(p.with_extension("ini.bak")).unwrap();
        assert_eq!(Settings::load_from(p.clone()).get("tema"), Some("suave"));
        // Gravação em segundo plano: a última é a que fica.
        for i in 0..50 {
            r.set("n", &i.to_string());
            r.save_later();
        }
        assert_eq!(Settings::load_from(p).get("n"), Some("49"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
