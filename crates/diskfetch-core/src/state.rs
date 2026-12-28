//! What DiskFetch installed. Disks change once booted, so this record, not a hash, is the truth.
use crate::storage::Storage;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub installs: Vec<Install>,
}

/// One copy of a package. Two copies of the same package are two installs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Install {
    pub package: String,
    /// Core folder, as in the database.
    pub core: String,
    pub dir: PathBuf,
    pub files: Vec<InstalledFile>,
    /// The disk size chosen, if not the published one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Its entry in the MiSTer menu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<Launcher>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Launcher {
    /// What Main calls this setup, and names its settings after.
    pub setname: String,
    /// The MGL file, from the SD card's root.
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledFile {
    pub name: String,
    pub slot: String,
}

impl Install {
    /// The name shown to the user: the main image's filename.
    pub fn title(&self) -> &str {
        self.files.first().map(|f| f.name.as_str()).unwrap_or("?")
    }
    /// Whether these are the same files, whatever else is recorded about them.
    pub fn same(&self, other: &Install) -> bool {
        self.dir == other.dir && self.title() == other.title()
    }
    pub fn present(&self) -> bool {
        self.files.first().is_some_and(|f| self.dir.join(&f.name).is_file())
    }
}

impl State {
    fn file(storage: &Storage) -> PathBuf {
        storage.config_dir().join("installed.json")
    }

    pub fn load(storage: &Storage) -> Result<State> {
        let path = Self::file(storage);
        match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} is damaged", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(e).with_context(|| format!("Can't read {}", path.display())),
        }
    }

    pub fn save(&self, storage: &Storage) -> Result<()> {
        write_atomic(&Self::file(storage), &serde_json::to_vec_pretty(self)?)
    }

    /// Replaces the record of the same files, or adds a new one.
    pub fn record(&mut self, mut new: Install) {
        // A reset disk keeps its place in the menu.
        let old = self.installs.iter().find(|i| i.same(&new)).and_then(|i| i.launcher.clone());
        new.launcher = new.launcher.or(old);
        self.forget(&new);
        self.installs.push(new);
    }

    pub fn forget(&mut self, old: &Install) {
        self.installs.retain(|i| !i.same(old));
    }
}

pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().context("No parent folder")?;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).with_context(|| format!("Can't write {}", tmp.display()))?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}
