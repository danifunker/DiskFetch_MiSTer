//! The published database (`db.json`).
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const FORMAT: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Db {
    pub v: u32,
    pub cores: Vec<Core>,
    pub packages: Vec<Package>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Core {
    /// Home folder as the wiki lists it. The key everywhere.
    pub folder: String,
    pub name: String,
    pub repo: String,
    /// Name in the core's CONF_STR; Main uses it for the home folder and saved mounts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_name: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub slots: BTreeMap<String, Slot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_nvram: Option<Download>,
}

impl Core {
    pub fn core_name(&self) -> &str {
        self.core_name.as_deref().unwrap_or(&self.folder)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Hdd,
    Cdrom,
    Floppy,
    Tape,
    Mo,
    Nvram,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Hdd => "Hard disk",
            Kind::Cdrom => "CD-ROM",
            Kind::Floppy => "Floppy",
            Kind::Tape => "Tape",
            Kind::Mo => "Optical disk",
            Kind::Nvram => "NVRAM",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slot {
    pub index: u8,
    pub kind: Kind,
    pub ext: Vec<String>,
    /// True for `SC` slots: Main reloads the last image from `config/<core>.s<index>`.
    pub remembered: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Package {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub cores: Vec<String>,
    pub downloads: Vec<Download>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Download {
    /// Tried in order.
    pub urls: Vec<String>,
    pub size: u64,
    pub sha1: String,
    /// When false the download is itself the single file in `files`.
    pub zip: bool,
    pub files: Vec<DbFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbFile {
    /// Path inside the zip; empty when the download isn't one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub member: String,
    pub name: String,
    pub size: u64,
    pub slot: String,
}

impl Package {
    pub fn files(&self) -> impl Iterator<Item = &DbFile> {
        self.downloads.iter().flat_map(|d| &d.files)
    }
    pub fn download_size(&self) -> u64 {
        self.downloads.iter().map(|d| d.size).sum()
    }
    pub fn installed_size(&self) -> u64 {
        self.files().map(|f| f.size).sum()
    }
}

impl Db {
    pub fn parse(text: &str) -> Result<Db> {
        let db: Db = serde_json::from_str(text).context("The database file is not valid")?;
        if db.v != FORMAT {
            bail!("The database needs a newer version of DiskDB");
        }
        for p in &db.packages {
            for d in &p.downloads {
                // The hash names the partial-download file, so it must be safe as a filename.
                if d.sha1.len() != 40 || !d.sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
                    bail!("{}: bad SHA-1", p.id);
                }
            }
            for f in p.files() {
                crate::names::validate(&f.name).with_context(|| p.id.clone())?;
            }
        }
        Ok(db)
    }
    pub fn core(&self, folder: &str) -> Option<&Core> {
        self.cores.iter().find(|c| c.folder.eq_ignore_ascii_case(folder))
    }
    pub fn package(&self, id: &str) -> Option<&Package> {
        self.packages.iter().find(|p| p.id == id)
    }
    pub fn packages_for<'a>(&'a self, folder: &'a str) -> impl Iterator<Item = &'a Package> + 'a {
        self.packages.iter().filter(move |p| p.cores.iter().any(|c| c == folder))
    }
}
