//! O que existe numa pasta: leitura, ordem e filtro. Sem janela e sem desenho.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

pub const HIDDEN: u32 = 0x2;
pub const SYSTEM: u32 = 0x4;
const READONLY: u32 = 0x1;
const DIRECTORY: u32 = 0x10;
const REPARSE: u32 = 0x400;
/// O conteúdo está só na nuvem (OneDrive…): abrir para fazer miniatura baixaria o arquivo.
const OFFLINE: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// Pastas principais e discos.
    Home,
    Dir(PathBuf),
}

impl Place {
    pub fn title(&self) -> String {
        match self {
            Place::Home => vitral_core::i18n::tr("Este computador").into_owned(),
            Place::Dir(p) => p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned()),
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        match self {
            Place::Home => None,
            Place::Dir(p) => Some(p),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Entry {
    pub name: String,
    /// O nome em minúsculas (ordem e filtro).
    key: String,
    pub dir: bool,
    pub size: u64,
    /// Data de modificação (FILETIME, UTC).
    pub time: u64,
    pub attr: u32,
    /// Caminho próprio: resultados da busca e a página inicial (o nome não basta).
    pub path: Option<PathBuf>,
    /// Discos: espaço livre (o `size` é o total).
    pub free: Option<u64>,
}

impl Entry {
    pub fn new(name: String, dir: bool, size: u64, time: u64, attr: u32) -> Self {
        let key = name.to_lowercase();
        Self { name, key, dir, size, time, attr, path: None, free: None }
    }

    pub fn at(name: String, path: PathBuf) -> Self {
        Self { path: Some(path), ..Self::new(name, true, 0, 0, DIRECTORY) }
    }

    pub fn hidden(&self) -> bool {
        self.attr & HIDDEN != 0
    }

    pub fn in_cloud(&self) -> bool {
        self.attr & OFFLINE != 0
    }

    /// Pasta com ícone próprio (o Windows marca com "só leitura" ou "sistema").
    pub fn own_icon(&self) -> bool {
        self.dir && self.attr & (READONLY | SYSTEM) != 0
    }

    pub fn ext(&self) -> &str {
        if self.dir {
            return "";
        }
        self.key.rsplit_once('.').map_or("", |(a, b)| if a.is_empty() { "" } else { b })
    }

    pub fn full(&self, base: Option<&Path>) -> PathBuf {
        match (&self.path, base) {
            (Some(p), _) => p.clone(),
            (None, Some(b)) => b.join(&self.name),
            (None, None) => PathBuf::from(&self.name),
        }
    }

    fn from_dir(e: &std::fs::DirEntry) -> Option<Self> {
        use std::os::windows::fs::MetadataExt;
        // No Windows isto não vai ao disco de novo: veio junto com a lista da pasta.
        let m = e.metadata().ok()?;
        let attr = m.file_attributes();
        Some(Self::new(e.file_name().to_string_lossy().into_owned(), attr & DIRECTORY != 0, m.file_size(), m.last_write_time(), attr))
    }
}

/// Tudo o que há na pasta (fora da thread da tela).
pub fn read(dir: &Path) -> std::io::Result<Vec<Entry>> {
    Ok(std::fs::read_dir(dir)?.flatten().filter_map(|e| Entry::from_dir(&e)).collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Name,
    Date,
    Kind,
    Size,
}

impl By {
    pub fn key(self) -> &'static str {
        match self {
            By::Name => "nome",
            By::Date => "data",
            By::Kind => "tipo",
            By::Size => "tamanho",
        }
    }

    pub fn from_key(k: &str) -> Self {
        [By::Date, By::Kind, By::Size].into_iter().find(|b| b.key() == k).unwrap_or(By::Name)
    }
}

/// "foto 2" vem antes de "foto 10". Os dois textos já em minúsculas.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    loop {
        match (x.first(), y.first()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(p), Some(q)) if p.is_ascii_digit() && q.is_ascii_digit() => {
                let number = |s: &[u8]| {
                    let zeros = s.iter().take_while(|c| **c == b'0').count();
                    let end = zeros + s[zeros..].iter().take_while(|c| c.is_ascii_digit()).count();
                    (zeros, end)
                };
                let ((za, ea), (zb, eb)) = (number(x), number(y));
                let r = (ea - za).cmp(&(eb - zb)).then_with(|| x[za..ea].cmp(&y[zb..eb]));
                if r != Ordering::Equal {
                    return r;
                }
                (x, y) = (&x[ea..], &y[eb..]);
            }
            (Some(p), Some(q)) => {
                if p != q {
                    return p.cmp(q);
                }
                (x, y) = (&x[1..], &y[1..]);
            }
        }
    }
}

/// Pastas sempre antes dos arquivos; empate decide pelo nome.
pub fn sort(v: &mut [Entry], by: By, desc: bool) {
    v.sort_unstable_by(|a, b| {
        let name = || natural(&a.key, &b.key);
        let r = match by {
            By::Name => name(),
            By::Date => a.time.cmp(&b.time).then_with(name),
            By::Kind => a.ext().cmp(b.ext()).then_with(name),
            By::Size => a.size.cmp(&b.size).then_with(name),
        };
        b.dir.cmp(&a.dir).then(if desc { r.reverse() } else { r })
    });
}

/// Índices que aparecem: sem os escondidos (a não ser que `hidden`) e só com o texto procurado.
pub fn visible(v: &[Entry], text: &str, hidden: bool) -> Vec<u32> {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    v.iter()
        .enumerate()
        .filter(|(_, e)| (hidden || !e.hidden()) && words.iter().all(|w| e.key.contains(w.as_str())))
        .map(|(i, _)| i as u32)
        .collect()
}

/// Procura pelo nome em todas as subpastas. `found` recebe os achados aos poucos e diz se continua.
pub fn search(dir: &Path, text: &str, hidden: bool, found: &mut dyn FnMut(Vec<Entry>) -> bool) {
    let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return;
    }
    let mut todo = std::collections::VecDeque::from([dir.to_path_buf()]);
    let mut batch = Vec::new();
    let mut sent = std::time::Instant::now();
    while let Some(d) = todo.pop_front() {
        for mut e in read(&d).unwrap_or_default() {
            if e.hidden() && !hidden {
                continue;
            }
            let p = d.join(&e.name);
            // Atalho de pasta (junção): não entra, para não dar voltas.
            if e.dir && e.attr & REPARSE == 0 {
                todo.push_back(p.clone());
            }
            if words.iter().all(|w| e.key.contains(w.as_str())) {
                e.path = Some(p);
                batch.push(e);
            }
        }
        if sent.elapsed().as_millis() > 120 {
            sent = std::time::Instant::now();
            if !found(std::mem::take(&mut batch)) {
                return;
            }
        }
    }
    found(batch);
}

/// Nome digitado serve para um arquivo? (as regras do Windows)
pub fn valid_name(n: &str) -> bool {
    let n = n.trim();
    !n.is_empty() && n != "." && n != ".." && !n.ends_with('.') && !n.contains(|c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c))
}

/// Pedaços do caminho para a barra: (nome, caminho até ali).
pub fn crumbs(p: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = p.ancestors().filter(|a| !a.as_os_str().is_empty()).map(|a| (Place::Dir(a.to_path_buf()).title(), a.to_path_buf())).collect();
    v.reverse();
    for (name, _) in &mut v {
        *name = name.trim_end_matches('\\').to_string();
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[Entry]) -> Vec<&str> {
        v.iter().map(|e| e.name.as_str()).collect()
    }

    fn sample() -> Vec<Entry> {
        vec![
            Entry::new("foto 10.jpg".into(), false, 5, 30, 0),
            Entry::new("Foto 2.jpg".into(), false, 9, 10, 0),
            Entry::new("zebra".into(), true, 0, 20, DIRECTORY),
            Entry::new("Álbum".into(), true, 0, 40, DIRECTORY),
            Entry::new("oculto.txt".into(), false, 1, 1, HIDDEN),
        ]
    }

    #[test]
    fn orders() {
        let mut v = sample();
        sort(&mut v, By::Name, false);
        assert_eq!(names(&v), ["zebra", "Álbum", "Foto 2.jpg", "foto 10.jpg", "oculto.txt"]);
        sort(&mut v, By::Size, true);
        assert_eq!(names(&v)[2..], ["Foto 2.jpg", "foto 10.jpg", "oculto.txt"]);
        sort(&mut v, By::Date, false);
        assert_eq!(names(&v), ["zebra", "Álbum", "oculto.txt", "Foto 2.jpg", "foto 10.jpg"]);
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural("a2", "a10"), Ordering::Less);
        assert_eq!(natural("a002", "a2"), Ordering::Less);
        assert_eq!(natural("a", "a1"), Ordering::Less);
        assert_eq!(natural("7", "7"), Ordering::Equal);
    }

    #[test]
    fn filters() {
        let v = sample();
        assert_eq!(visible(&v, "", false).len(), 4);
        assert_eq!(visible(&v, "", true).len(), 5);
        assert_eq!(visible(&v, "FOTO 2", false), [1]);
        assert_eq!(visible(&v, "ál", false), [3]);
    }

    #[test]
    fn extension_and_names() {
        assert_eq!(Entry::new("a.TAR.GZ".into(), false, 0, 0, 0).ext(), "gz");
        assert_eq!(Entry::new(".gitignore".into(), false, 0, 0, 0).ext(), "");
        assert_eq!(Entry::new("v1.0".into(), true, 0, 0, 0).ext(), "");
        assert!(valid_name("relatório final.pdf") && !valid_name("a/b") && !valid_name("  ") && !valid_name("x."));
    }

    #[test]
    fn path_pieces() {
        let c = crumbs(Path::new(r"D:\Code\VitralNT"));
        assert_eq!(c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["D:", "Code", "VitralNT"]);
        assert_eq!(c[0].1, PathBuf::from(r"D:\"));
    }

    #[test]
    fn searches_subfolders() {
        let d = std::env::temp_dir().join(format!("vitral-busca-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/Nota Fiscal.txt"), "x").unwrap();
        std::fs::write(d.join("outra.txt"), "x").unwrap();
        let mut got = Vec::new();
        search(&d, "nota fis", false, &mut |v| {
            got.extend(v);
            true
        });
        assert_eq!(names(&got), ["Nota Fiscal.txt"]);
        assert_eq!(got[0].full(None), d.join("a/b/Nota Fiscal.txt"));
        let _ = std::fs::remove_dir_all(d);
    }
}
