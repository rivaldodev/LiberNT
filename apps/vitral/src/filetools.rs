//! Ferramentas de arquivos da busca: pastas favoritas, arquivos recentes, renomear em lote,
//! achar duplicados e ver o que ocupa espaço. O trabalho pesado roda numa thread que termina
//! sozinha; nada fica rodando parado.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Para o app: um trabalho de fundo terminou (o resultado fica em `take_done`).
pub const WM_APP_TOOL_DONE: u32 = WM_APP + 62;

static DONE: Mutex<Vec<(String, String, Option<PathBuf>)>> = Mutex::new(Vec::new());

/// Resultados prontos: (título, detalhe, relatório para abrir).
pub fn take_done() -> Vec<(String, String, Option<PathBuf>)> {
    std::mem::take(&mut *DONE.lock().unwrap())
}

fn finish(target: isize, title: String, text: String, report: Option<PathBuf>) {
    DONE.lock().unwrap().push((title, text, report));
    unsafe {
        let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_TOOL_DONE, WPARAM(0), LPARAM(0));
    }
}

// ---------- Pastas favoritas ----------

fn favorites_file() -> PathBuf {
    vitral_core::paths::data_dir().join("pastas_favoritas.txt")
}

pub fn favorites() -> Vec<PathBuf> {
    std::fs::read_to_string(favorites_file()).map(|t| t.lines().filter(|l| !l.trim().is_empty()).map(PathBuf::from).collect()).unwrap_or_default()
}

/// Liga ou desliga a pasta nos favoritos. Devolve true se ficou favorita.
pub fn toggle_favorite(dir: &Path) -> bool {
    let mut v = favorites();
    let had = v.iter().position(|p| p == dir);
    match had {
        Some(i) => {
            v.remove(i);
        }
        None => v.push(dir.to_path_buf()),
    }
    let text: String = v.iter().map(|p| format!("{}\n", p.display())).collect();
    let _ = vitral_core::safefile::write(&favorites_file(), text);
    had.is_none()
}

// ---------- Arquivos recentes (a lista do próprio Windows) ----------

/// Os arquivos abertos por último, do mais novo para o mais antigo (atalhos da pasta Recentes).
pub fn recent(max: usize) -> Vec<PathBuf> {
    let Some(dir) = std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join(r"Microsoft\Windows\Recent")) else { return Vec::new() };
    let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")))
                .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().take(max).map(|x| x.1).collect()
}

// ---------- Renomear em lote ----------

/// Nomes novos: `#` vira o número (com zeros à esquerda conforme a quantidade); sem `#`,
/// o número vai no fim. A extensão de cada arquivo fica.
pub fn new_names(files: &[PathBuf], pattern: &str) -> Vec<(PathBuf, PathBuf)> {
    let digits = files.len().to_string().len();
    files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let n = format!("{:0digits$}", i + 1);
            let base = if pattern.contains('#') { pattern.replacen('#', &n, 1) } else { format!("{pattern} {n}") };
            let name = match f.extension() {
                Some(e) if f.is_file() => format!("{base}.{}", e.to_string_lossy()),
                _ => base,
            };
            (f.clone(), f.with_file_name(name))
        })
        .collect()
}

fn undo_file() -> PathBuf {
    vitral_core::paths::data_dir().join("ultimo_renomear.txt")
}

/// Renomeia (sem passar por cima de nada) e guarda como desfazer. Devolve quantos mudaram.
pub fn rename(files: &[PathBuf], pattern: &str) -> Result<usize, &'static str> {
    let pattern = pattern.trim();
    if pattern.is_empty() || pattern.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
        return Err("Nome inválido: não use \\ / : * ? \" < > |");
    }
    let plan = new_names(files, pattern);
    if plan.iter().any(|(a, b)| a != b && b.exists()) {
        return Err("Já existe um arquivo com um desses nomes. Nada foi renomeado.");
    }
    let mut done = Vec::new();
    for (a, b) in &plan {
        if a == b {
            continue;
        }
        if std::fs::rename(a, b).is_err() {
            // Volta o que já mudou: tudo ou nada.
            for (x, y) in done.iter().rev() {
                let _ = std::fs::rename(y, x);
            }
            return Err("Um arquivo está aberto ou protegido. Nada foi renomeado.");
        }
        done.push((a.clone(), b.clone()));
    }
    let text: String = done.iter().map(|(a, b)| format!("{}\t{}\n", a.display(), b.display())).collect();
    let _ = std::fs::write(undo_file(), text);
    Ok(done.len())
}

/// Desfaz o último renomear. Devolve quantos voltaram.
pub fn undo_rename() -> usize {
    let Ok(t) = std::fs::read_to_string(undo_file()) else { return 0 };
    let mut n = 0;
    for l in t.lines() {
        if let Some((a, b)) = l.split_once('\t') {
            if !Path::new(a).exists() && std::fs::rename(b, a).is_ok() {
                n += 1;
            }
        }
    }
    let _ = std::fs::remove_file(undo_file());
    n
}

// ---------- Percorrer pastas ----------

/// Todos os arquivos dentro de `dir` (sem seguir atalhos de pasta/junções), com o tamanho.
fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64)>, limit: usize) {
    use std::os::windows::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if out.len() >= limit {
            return;
        }
        let Ok(m) = e.metadata() else { continue };
        // 0x400 = ponto de nova análise (junção, link): pular evita voltas infinitas.
        if m.file_attributes() & 0x400 != 0 {
            continue;
        }
        if m.is_dir() {
            walk(&e.path(), out, limit);
        } else {
            out.push((e.path(), m.len()));
        }
    }
}

pub fn human(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1073741824.0 {
        format!("{:.1} GB", b / 1073741824.0)
    } else if b >= 1048576.0 {
        format!("{:.1} MB", b / 1048576.0)
    } else if b >= 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn report_path(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("VitralNT");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(name)
}

fn write_report(name: &str, text: &str) -> Option<PathBuf> {
    let p = report_path(name);
    // Com BOM para o Bloco de Notas abrir os acentos certo.
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(text.replace('\n', "\r\n").as_bytes());
    std::fs::write(&p, bytes).ok()?;
    Some(p)
}

// ---------- Duplicados ----------

fn hash_file(p: &Path, max: Option<u64>) -> Option<u128> {
    let mut f = std::fs::File::open(p).ok()?;
    let (mut a, mut b) = (0xcbf29ce484222325u64, 0x84222325cbf29ce4u64);
    let mut buf = vec![0u8; 64 * 1024];
    let mut read = 0u64;
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        for &x in &buf[..n] {
            a = (a ^ x as u64).wrapping_mul(0x100000001b3);
            b = (b ^ x as u64).wrapping_mul(0x100000001b3).rotate_left(5);
        }
        read += n as u64;
        if max.is_some_and(|m| read >= m) {
            break;
        }
    }
    Some((a as u128) << 64 | b as u128)
}

/// Grupos de arquivos iguais (mesmo tamanho e mesmo conteúdo).
pub fn find_duplicates(files: Vec<(PathBuf, u64)>) -> Vec<(u64, Vec<PathBuf>)> {
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for (p, s) in files.into_iter().filter(|f| f.1 > 0) {
        by_size.entry(s).or_default().push(p);
    }
    let mut groups = Vec::new();
    for (size, list) in by_size.into_iter().filter(|g| g.1.len() > 1) {
        // Primeiro só o começo do arquivo; os que baterem, o arquivo inteiro.
        let mut quick: HashMap<u128, Vec<PathBuf>> = HashMap::new();
        for p in list {
            if let Some(h) = hash_file(&p, Some(64 * 1024)) {
                quick.entry(h).or_default().push(p);
            }
        }
        for (_, same) in quick.into_iter().filter(|g| g.1.len() > 1) {
            let mut full: HashMap<u128, Vec<PathBuf>> = HashMap::new();
            for p in same {
                let h = if size <= 64 * 1024 { hash_file(&p, Some(64 * 1024)) } else { hash_file(&p, None) };
                if let Some(h) = h {
                    full.entry(h).or_default().push(p);
                }
            }
            groups.extend(full.into_values().filter(|g| g.len() > 1).map(|g| (size, g)));
        }
    }
    groups.sort_by(|a, b| (b.0 * (b.1.len() as u64 - 1)).cmp(&(a.0 * (a.1.len() as u64 - 1))));
    groups
}

pub fn start_duplicates(target: HWND, dir: PathBuf) {
    let t = target.0 as isize;
    std::thread::spawn(move || {
        let mut files = Vec::new();
        walk(&dir, &mut files, 200_000);
        let groups = find_duplicates(files);
        let waste: u64 = groups.iter().map(|g| g.0 * (g.1.len() as u64 - 1)).sum();
        let mut text = format!("Duplicados em {}\n{} grupo(s); {} poderiam ser liberados apagando as cópias.\n\n", dir.display(), groups.len(), human(waste));
        for (size, g) in groups.iter().take(500) {
            text.push_str(&format!("{} cada:\n", human(*size)));
            for p in g {
                text.push_str(&format!("   {}\n", p.display()));
            }
            text.push('\n');
        }
        let report = if groups.is_empty() { None } else { write_report("duplicados.txt", &text) };
        let title = format!("{} {}", groups.len(), vitral_core::i18n::tr("grupo(s) de arquivos duplicados"));
        finish(t, title, format!("{} · {}", human(waste), dir.display()), report);
    });
}

// ---------- O que ocupa espaço ----------

pub fn start_storage(target: HWND, dir: PathBuf) {
    let t = target.0 as isize;
    std::thread::spawn(move || {
        let mut items: Vec<(u64, PathBuf)> = Vec::new();
        let mut loose = 0u64;
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let Ok(m) = e.metadata() else { continue };
                if m.is_dir() {
                    let mut files = Vec::new();
                    walk(&e.path(), &mut files, 2_000_000);
                    items.push((files.iter().map(|f| f.1).sum(), e.path()));
                } else {
                    loose += m.len();
                    items.push((m.len(), e.path()));
                }
            }
        }
        let _ = loose;
        items.sort_by(|a, b| b.0.cmp(&a.0));
        let total: u64 = items.iter().map(|i| i.0).sum();
        let mut text = format!("O que ocupa espaço em {}\nTotal: {}\n\n", dir.display(), human(total));
        for (s, p) in items.iter().take(60) {
            let pct = if total > 0 { *s as f64 * 100.0 / total as f64 } else { 0.0 };
            let bar = "█".repeat((pct / 4.0).round() as usize);
            text.push_str(&format!("{:>9}  {:>5.1}%  {:<25} {}\n", human(*s), pct, bar, p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()));
        }
        let report = write_report("espaco.txt", &text);
        let top = items.first().map(|(s, p)| format!("{} · {}", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), human(*s))).unwrap_or_default();
        finish(t, format!("{} {}", human(total), vitral_core::i18n::tr("nesta pasta")), top, report);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_plan_keeps_extensions_and_numbers() {
        let dir = std::env::temp_dir().join("vitral-teste-renomear");
        let _ = std::fs::create_dir_all(&dir);
        let files: Vec<PathBuf> = (0..12).map(|i| dir.join(format!("x{i}.jpg"))).collect();
        for f in &files {
            let _ = std::fs::write(f, b"a");
        }
        let plan = new_names(&files, "Férias #");
        assert_eq!(plan[0].1.file_name().unwrap(), "Férias 01.jpg");
        assert_eq!(plan[11].1.file_name().unwrap(), "Férias 12.jpg");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicates_are_grouped_by_content() {
        let dir = std::env::temp_dir().join("vitral-teste-duplicados");
        let _ = std::fs::create_dir_all(dir.join("sub"));
        std::fs::write(dir.join("a.txt"), b"igual").unwrap();
        std::fs::write(dir.join("sub").join("b.txt"), b"igual").unwrap();
        std::fs::write(dir.join("c.txt"), b"outro").unwrap();
        let mut files = Vec::new();
        walk(&dir, &mut files, 1000);
        let g = find_duplicates(files);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].1.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
