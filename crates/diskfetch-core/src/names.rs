//! Filenames that work on exFAT and FAT32, which is what MiSTer cards use.
use anyhow::{bail, Result};
use std::path::Path;

pub const MAX_LEN: usize = 120;

pub fn validate(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("Enter a name");
    }
    if name.len() > MAX_LEN {
        bail!("That name is too long");
    }
    if let Some(c) = name.chars().find(|c| c.is_control() || r#"<>:"/\|?*"#.contains(*c)) {
        bail!("Names can't contain {c:?}");
    }
    if name.starts_with(['.', ' ']) || name.ends_with(['.', ' ']) {
        bail!("Names can't start or end with a dot or space");
    }
    Ok(())
}

/// A name for a file or folder made from a title: `Macintosh SE/30` becomes `Macintosh SE-30`.
pub fn clean(title: &str) -> String {
    let t: String = title.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '-' } else { c }).take(80).collect();
    let t = t.trim_matches(['.', ' ']);
    if t.is_empty() { "Disk".into() } else { t.to_string() }
}

pub fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

pub fn join(stem: &str, ext: &str) -> String {
    if ext.is_empty() {
        stem.to_string()
    } else {
        format!("{stem}.{ext}")
    }
}

/// Case-insensitive on purpose: exFAT is, and test machines may not be.
pub fn exists(dir: &Path, name: &str) -> bool {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .any(|e| e.file_name().to_string_lossy().to_lowercase() == name.to_lowercase())
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_unsafe_names() {
        for bad in ["", "  ", "../x", "a/b", "a\\b", "a:b", ".hidden", "end.", "x\n"] {
            assert!(validate(bad).is_err(), "{bad:?}");
        }
        for ok in ["System 7.5 (2).vhd", "Dev & Test", "日本"] {
            assert!(validate(ok).is_ok(), "{ok:?}");
        }
    }
}
