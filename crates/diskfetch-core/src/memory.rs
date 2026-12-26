//! Keeping a zip in memory instead of writing it to a slow card first.
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Memory {
    pub dir: PathBuf,
    /// Largest file to keep there.
    pub limit: u64,
}

/// MiSTer's /tmp is in memory. Elsewhere it may be a disk, and then this gives `None`.
pub fn detect() -> Option<Memory> {
    detect_in(Path::new("/tmp"), &std::fs::read_to_string("/proc/mounts").ok()?, &std::fs::read_to_string("/proc/meminfo").ok()?)
}

fn detect_in(tmp: &Path, mounts: &str, meminfo: &str) -> Option<Memory> {
    let in_memory = mounts.lines().rev().find_map(|l| {
        let mut f = l.split(' ').skip(1);
        (f.next()? == tmp.to_str()?).then(|| f.next() == Some("tmpfs"))
    })?;
    if !in_memory {
        return None;
    }
    let kb: u64 = meminfo.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?.split_whitespace().next()?.parse().ok()?;
    // Leave half for MiSTer itself, and some of /tmp for others.
    let room = crate::storage::free_space(tmp).ok()?.saturating_sub(16 << 20);
    Some(Memory { dir: tmp.join("diskfetch"), limit: (kb * 1024 / 2).min(room) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_tmpfs_counts() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().display();
        let info = "MemTotal: 500000 kB\nMemAvailable: 1000 kB\n";
        let m = detect_in(t.path(), &format!("tmpfs {p} tmpfs rw 0 0\n"), info).unwrap();
        assert_eq!(m.limit, 512_000);
        assert!(detect_in(t.path(), &format!("/dev/sda {p} ext4 rw 0 0\n"), info).is_none());
        assert!(detect_in(t.path(), "proc /proc proc rw 0 0\n", info).is_none());
    }
}
