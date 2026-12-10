// Where an `include` (`כלול`) points. hebrewlang has no module system:
// an include is always a file of the program's own.

use std::path::{Path, PathBuf};

/// Where `include p` in a file in `dir` points: `p` next to the file, with
/// `.heb` (or `.cfl`) added if it has no extension, or `p/<last part>.heb`
/// for a folder. Err: the path it looked for first.
pub fn resolve(dir: &Path, p: &str) -> Result<PathBuf, PathBuf> {
    let rel = p.replace('\\', "/");
    let mut tries = vec![];
    if Path::new(&rel).extension().is_some() {
        tries.push(dir.join(&rel));
    } else {
        for ext in ["heb", "cfl"] {
            tries.push(dir.join(format!("{}.{}", rel, ext)));
        }
        if let Some(last) = rel.rsplit('/').next().filter(|l| !l.is_empty()) {
            for ext in ["heb", "cfl"] {
                tries.push(dir.join(&rel).join(format!("{}.{}", last, ext)));
            }
        }
    }
    match tries.iter().find(|f| f.is_file()) {
        Some(f) => Ok(f.clone()),
        None => Err(tries[0].clone()),
    }
}
