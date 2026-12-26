//! How fast drives write, so a long wait is announced instead of discovered.
use crate::state::write_atomic;
use crate::storage::Storage;
use anyhow::Result;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

/// Anything shorter says more about caches than about the drive.
const ENOUGH: u64 = 8 << 20;
const PROBE: usize = 4 << 20;

type Speeds = BTreeMap<String, u64>;

fn file(storage: &Storage) -> std::path::PathBuf {
    storage.config_dir().join("speeds.json")
}

fn load(storage: &Storage) -> Speeds {
    std::fs::read(file(storage)).ok().and_then(|t| serde_json::from_slice(&t).ok()).unwrap_or_default()
}

fn drive_of(storage: &Storage, path: &Path) -> Option<String> {
    storage.drives.iter().find(|d| path.starts_with(&d.path)).map(|d| d.path.display().to_string())
}

/// Remembers how fast an image was really unpacked to the drive holding `path`.
pub fn learn(storage: &Storage, path: &Path, bytes: u64, took: Duration) {
    if bytes < ENOUGH {
        return;
    }
    save(storage, path, (bytes as f64 / took.as_secs_f64().max(0.001)) as u64);
}

fn save(storage: &Storage, path: &Path, rate: u64) {
    if let Some(drive) = drive_of(storage, path) {
        let mut all = load(storage);
        all.insert(drive, rate.max(1));
        // Only an estimate: failing to store it mustn't fail the install.
        let _ = serde_json::to_vec_pretty(&all).map(|t| write_atomic(&file(storage), &t));
    }
}

/// Bytes per second for the drive holding `path`: as learned, else from a quick test.
pub fn expected(storage: &Storage, path: &Path) -> Option<u64> {
    let drive = drive_of(storage, path)?;
    if let Some(rate) = load(storage).get(&drive) {
        return Some((*rate).max(1));
    }
    let rate = probe(Path::new(&drive)).ok()?;
    save(storage, path, rate);
    Some(rate)
}

fn probe(drive: &Path) -> Result<u64> {
    let path = drive.join(".diskfetch_speed");
    let result = (|| -> Result<u64> {
        let start = Instant::now();
        let mut f = std::fs::File::create(&path)?;
        let block = vec![0x5au8; 1 << 20];
        for _ in 0..PROBE / block.len() {
            f.write_all(&block)?;
        }
        f.sync_all()?;
        Ok((PROBE as f64 / start.elapsed().as_secs_f64().max(0.001)) as u64)
    })();
    let _ = std::fs::remove_file(&path);
    Ok(result?.max(1))
}

pub fn about(bytes: u64, rate: u64) -> String {
    match bytes / rate.max(1) {
        0..=59 => "under a minute".into(),
        60..=89 => "about a minute".into(),
        s => format!("about {} minutes", (s + 30) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn learns_probes_and_describes() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(t.path().join("media/fat")).unwrap();
        let s = Storage::detect(t.path());
        let dir = t.path().join("media/fat/games/X");
        assert!(expected(&s, &dir).unwrap() > 0);
        assert!(!t.path().join("media/fat/.diskfetch_speed").exists());
        learn(&s, &dir, 34 << 20, Duration::from_secs(10));
        assert_eq!(expected(&s, &dir).unwrap(), (34 << 20) / 10);
        learn(&s, &dir, 100, Duration::from_secs(1));
        assert_eq!(expected(&s, &dir).unwrap(), (34 << 20) / 10, "tiny files teach nothing");
        assert_eq!(about(4_294_967_296, 3_400_000), "about 21 minutes");
        assert_eq!(about(21_000_000, 3_400_000), "under a minute");
    }
}
