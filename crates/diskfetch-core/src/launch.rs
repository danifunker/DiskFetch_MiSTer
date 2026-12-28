//! Launchers: an entry in the MiSTer menu for each installed disk.
//!
//! The database brings an MGL file with each disk. It names the core and gives the disk a setup
//! of its own, so Main keeps its mounts, settings and Mac PRAM apart from the core's usual ones.
//! What the setup loads is saved the way Main saves it, so nothing has to be timed or reset.
use crate::db::{Core, Db, Package};
use crate::state::{write_atomic, Install, Launcher, State};
use crate::storage::Storage;
use crate::{mount, names};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// Main's limit for a setup name, without the end marker.
pub const NAME_MAX: usize = 31;
/// The menu only shows folders that start with an underscore, and shows them without it.
const FOLDER: &str = "_DiskFetch";

const OPEN: &str = "<setname same_dir=\"1\">";
const CLOSE: &str = "</setname>";

/// The setup name in an MGL.
pub fn setname(mgl: &str) -> Option<&str> {
    let (_, rest) = mgl.split_once(OPEN)?;
    rest.split_once(CLOSE).map(|(n, _)| n)
}

fn with_setname(mgl: &str, name: &str) -> Option<String> {
    let (before, rest) = mgl.split_once(OPEN)?;
    let (_, after) = rest.split_once(CLOSE)?;
    Some(format!("{before}{OPEN}{name}{CLOSE}{after}"))
}

/// Where to find it, as the menu shows it.
pub fn menu_path(l: &Launcher) -> String {
    let parts = l.file.split('/').map(|p| p.trim_start_matches('_').trim_end_matches(".mgl"));
    parts.collect::<Vec<_>>().join(" > ")
}

fn path(storage: &Storage, l: &Launcher) -> PathBuf {
    storage.fat().join(&l.file)
}

/// Gives an install its launcher, if the database has one for it.
pub fn add(storage: &Storage, core: &Core, package: &Package, install: &Install) -> Result<Option<Launcher>> {
    let Some(mgl) = package.mgl.get(&core.folder) else { return Ok(None) };
    let mut state = State::load(storage)?;
    let at = state.installs.iter().position(|i| i.same(install)).context("This install isn't recorded")?;
    if let Some(l) = &state.installs[at].launcher {
        write_atomic(&path(storage, l), with_setname(mgl, &l.setname).context("Bad launcher")?.as_bytes())?;
        return Ok(Some(l.clone()));
    }

    let base = setname(mgl).context("The launcher has no setup name")?;
    names::validate(base)?;
    let used = |n: &str| state.installs.iter().filter_map(|i| i.launcher.as_ref()).any(|l| l.setname.eq_ignore_ascii_case(n));
    let name = numbered(base, |n| {
        let n = &n[..n.len().min(NAME_MAX)];
        used(n) || config_files(storage, n).next().is_some()
    });
    let folder = format!("{FOLDER}/_{}", names::clean(&core.name));
    let dir = storage.fat().join(&folder);
    // A copy the user named is listed under that name too.
    let published = package.files().next().and_then(|f| core.slots.get(&f.slot)?.fit(&f.name));
    let own_name = published.as_deref() != Some(install.title());
    let title = names::clean(&match own_name {
        true => format!("{} - {}", package.title, names::split(install.title()).0),
        false => package.title.clone(),
    });
    let shown = numbered_title(&title, |t| names::exists(&dir, &format!("{t}.mgl")));
    let launcher = Launcher { setname: name, file: format!("{folder}/{shown}.mgl") };

    mount::mount_as(storage, core, install, &launcher.setname)?;
    write_atomic(&path(storage, &launcher), with_setname(mgl, &launcher.setname).context("Bad launcher")?.as_bytes())?;
    state.installs[at].launcher = Some(launcher.clone());
    state.save(storage)?;
    Ok(Some(launcher))
}

/// `name`, or `name-2` and so on, cut to what Main keeps.
fn numbered(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let cut = |keep: usize| base.chars().take(keep).collect::<String>();
    std::iter::once(cut(NAME_MAX))
        .chain((2..).map(|n| format!("{}-{n}", cut(NAME_MAX - 1 - n.to_string().len()))))
        .find(|n| !taken(n))
        .unwrap()
}

fn numbered_title(base: &str, taken: impl Fn(&str) -> bool) -> String {
    std::iter::once(base.to_string()).chain((2..).map(|n| format!("{base} ({n})"))).find(|n| !taken(n)).unwrap()
}

/// Brings launchers up to date: corrected ones from the database, and any that are missing.
/// Says what couldn't be done.
pub fn sync(storage: &Storage, db: &Db) -> Vec<String> {
    let mut trouble = vec![];
    for i in State::load(storage).map(|s| s.installs).unwrap_or_default() {
        let (Some(core), Some(package)) = (db.core(&i.core), db.package(&i.package)) else { continue };
        let Some(mgl) = package.mgl.get(&core.folder).filter(|_| i.present()) else { continue };
        let current = i.launcher.as_ref().and_then(|l| {
            let want = with_setname(mgl, &l.setname)?;
            Some(std::fs::read_to_string(path(storage, l)).ok()? == want)
        });
        if current != Some(true) {
            if let Err(e) = add(storage, core, package, &i) {
                trouble.push(format!("{}: {e:#}", i.title()));
            }
        }
    }
    trouble
}

/// Everything Main keeps for a setup: its mounts, settings and volume.
fn config_files<'a>(storage: &Storage, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    std::fs::read_dir(storage.fat().join("config")).into_iter().flatten().flatten().map(|e| e.path()).filter(move |p| {
        let f = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
        let n = name.to_lowercase();
        f.strip_prefix(&n).is_some_and(|rest| rest.starts_with('.') || rest == "_volume.cfg")
    })
}

pub fn remove(storage: &Storage, l: &Launcher) -> Result<()> {
    let file = path(storage, l);
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    for f in config_files(storage, &l.setname).collect::<Vec<_>>() {
        std::fs::remove_file(f)?;
    }
    // Only if they're empty: anything else in there isn't ours.
    let core = file.parent().unwrap_or(Path::new(""));
    let _ = std::fs::remove_dir(core);
    let _ = std::fs::remove_dir(storage.fat().join(FOLDER));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_stay_unique_and_short() {
        let long = "a-very-long-package-name-that-goes-on";
        assert_eq!(numbered(long, |_| false).len(), NAME_MAX);
        let n = numbered(long, |n| !n.ends_with("-12"));
        assert!(n.len() == NAME_MAX && n.ends_with("-12"));
        let mgl = "<a>\n\t<setname same_dir=\"1\">x</setname>\n</a>";
        assert_eq!(setname(mgl), Some("x"));
        assert_eq!(setname(&with_setname(mgl, "y-2").unwrap()), Some("y-2"));
        let l = Launcher { setname: "x".into(), file: "_DiskFetch/_Macintosh SE-30/System 7.1.mgl".into() };
        assert_eq!(menu_path(&l), "DiskFetch > Macintosh SE-30 > System 7.1");
    }
}
