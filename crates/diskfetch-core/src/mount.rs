//! Sets the image a core loads at start, by writing the file Main itself keeps for it.
use crate::db::Core;
use crate::state::{write_atomic, Install};
use crate::storage::Storage;
use anyhow::{bail, Context, Result};
use std::path::PathBuf;

/// Main saves its whole path buffer, so the file is always this long.
const RECORD: usize = 1024;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Mounted {
    pub mounted: Vec<String>,
    /// Slots Main doesn't remember: the user picks these in the core's menu.
    pub manual: Vec<String>,
}

fn record_path(storage: &Storage, name: &str, index: u8) -> PathBuf {
    storage.fat().join("config").join(format!("{name}.s{index}"))
}

/// For the core as it starts from the menu.
pub fn mount(storage: &Storage, core: &Core, install: &Install) -> Result<Mounted> {
    let out = mount_as(storage, core, install, core.core_name())?;
    if !install.files.iter().any(|f| f.slot == "nvram") {
        forget_nvram(storage, core, install)?;
    }
    Ok(out)
}

/// For a setup with a name of its own.
pub fn mount_as(storage: &Storage, core: &Core, install: &Install, name: &str) -> Result<Mounted> {
    // Main can be told to run from USB; its config and relative paths then live there instead.
    let device = std::fs::read(storage.fat().join("config/device.bin")).unwrap_or_default();
    if device.iter().any(|b| *b != 0) {
        bail!("MiSTer is set to use USB as its main storage. Pick the disk in the core's menu instead.");
    }
    let mut out = Mounted::default();
    for f in &install.files {
        let Some(slot) = core.slots.get(&f.slot) else { continue };
        let what = format!("{}: {}", slot.kind.label(), f.name);
        if !slot.remembered {
            out.manual.push(what);
            continue;
        }
        let path = storage.main_path(&install.dir.join(&f.name)).context("That drive isn't connected")?;
        if path.len() >= RECORD {
            bail!("The path is too long");
        }
        let mut data = path.into_bytes();
        data.resize(RECORD, 0);
        write_atomic(&record_path(storage, name, slot.index), &data)?;
        out.mounted.push(what);
    }
    Ok(out)
}

/// The settings of another disk DiskFetch installed would confuse this one, so stop loading them.
/// A file the user chose is left alone.
fn forget_nvram(storage: &Storage, core: &Core, install: &Install) -> Result<()> {
    let state = crate::state::State::load(storage)?;
    let others = state.installs.iter().filter(|i| i.core == install.core && install.files.iter().any(|f| f.slot == "disk0"));
    for (dir, f) in others.flat_map(|i| i.files.iter().map(move |f| (&i.dir, f))).filter(|(_, f)| f.slot == "nvram") {
        let theirs = storage.main_path(&dir.join(&f.name));
        if theirs.is_some() && current(storage, core, "nvram") == theirs {
            std::fs::remove_file(record_path(storage, core.core_name(), core.slots["nvram"].index))?;
        }
    }
    Ok(())
}

/// The path a slot will load at start, as Main wrote it.
pub fn current(storage: &Storage, core: &Core, slot: &str) -> Option<String> {
    let data = std::fs::read(record_path(storage, core.core_name(), core.slots.get(slot)?.index)).ok()?;
    let end = data.iter().position(|b| *b == 0).unwrap_or(data.len());
    let s = String::from_utf8_lossy(&data[..end]).into_owned();
    (!s.is_empty()).then_some(s)
}

/// Clears saved mounts that point at an install about to be deleted.
pub fn unmount(storage: &Storage, core: &Core, install: &Install) -> Result<()> {
    for f in &install.files {
        let Some(slot) = core.slots.get(&f.slot) else { continue };
        let ours = storage.main_path(&install.dir.join(&f.name));
        if ours.is_some() && current(storage, core, &f.slot) == ours {
            std::fs::remove_file(record_path(storage, core.core_name(), slot.index))?;
        }
    }
    Ok(())
}
