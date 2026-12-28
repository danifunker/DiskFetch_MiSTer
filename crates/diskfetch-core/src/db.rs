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

/// Plain disk images, the same whatever they're called.
const RAW: [&str; 5] = ["img", "hda", "vhd", "raw", "hdv"];

impl Slot {
    /// Extensions can end in `*`, as in cores' own menus.
    fn takes(&self, ext: &str) -> bool {
        self.ext.iter().any(|e| match e.strip_suffix('*') {
            Some(start) => ext.starts_with(start),
            None => e == ext,
        })
    }

    /// The name a file needs for this slot, or nothing if the slot can't take it. A plain hard
    /// disk image gets whichever of its extensions the core lists.
    pub fn fit(&self, name: &str) -> Option<String> {
        let (stem, ext) = crate::names::split(name);
        let ext = ext.to_lowercase();
        if self.takes(&ext) {
            return Some(name.to_string());
        }
        let other = RAW.iter().find(|e| self.takes(e))?;
        (self.kind == Kind::Hdd && RAW.contains(&ext.as_str())).then(|| crate::names::join(stem, other))
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// The added database this came from; nothing for DiskDB.
    #[serde(skip)]
    pub source: Option<String>,
    /// How the main disk can be made bigger; nothing if it can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resize: Option<Resize>,
    /// The launcher (MGL file) for each core, by folder.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mgl: BTreeMap<String, String>,
    pub downloads: Vec<Download>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resize {
    /// The partition that grows, counted from 1 as in the partition map.
    pub partition: u32,
    /// Whole-disk sizes that have been tried, in bytes.
    pub sizes: Vec<u64>,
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
            bail!("The database needs a newer version of DiskFetch");
        }
        // Folders and names end up in paths, and databases can come from anyone.
        for c in &db.cores {
            crate::names::validate(&c.folder)?;
            crate::names::validate(c.core_name())?;
        }
        for p in &db.packages {
            if p.id.is_empty() || p.id.contains('/') {
                bail!("Bad package id {:?}", p.id);
            }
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
    /// Adds another database. Its ids get `source/` in front, so two lists can use the same one.
    /// For a core both describe, the first description with slots wins.
    pub fn join(&mut self, other: Db, source: Option<&str>) {
        for c in other.cores {
            match self.cores.iter_mut().find(|k| k.folder.eq_ignore_ascii_case(&c.folder)) {
                Some(k) if k.slots.is_empty() => *k = Core { folder: k.folder.clone(), ..c },
                Some(_) => {}
                None => self.cores.push(c),
            }
        }
        for mut p in other.packages {
            // Spell cores as we do, and drop any that can't take these files.
            p.cores = p
                .cores
                .iter()
                .filter_map(|f| self.core(f))
                .filter(|c| p.files().all(|f| c.slots.contains_key(&f.slot)))
                .map(|c| c.folder.clone())
                .collect();
            p.mgl = p.mgl.into_iter().filter_map(|(f, m)| Some((self.core(&f)?.folder.clone(), m))).collect();
            if let Some(s) = source {
                p.id = format!("{s}/{}", p.id);
                p.source = Some(s.into());
            }
            if !p.cores.is_empty() {
                self.packages.push(p);
            }
        }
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
