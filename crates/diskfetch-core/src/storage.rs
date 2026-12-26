//! Where files can go, following Main_MiSTer's `findPrefixDir` search order.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

const GAMES: &str = "games";

/// One place that can hold a `games` folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub label: String,
    pub path: PathBuf,
    /// How Main writes this path in saved mounts, relative to /media/fat.
    pub main_prefix: String,
    /// FAT32 can't hold files of 4 GiB or more.
    pub fat32: bool,
}

#[derive(Debug, Clone)]
pub struct Storage {
    root: PathBuf,
    /// Highest priority first.
    pub drives: Vec<Drive>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    pub drive: usize,
    pub path: PathBuf,
}

impl Storage {
    /// `root` is `/` on a MiSTer; anywhere else it is a folder standing in for it.
    pub fn detect(root: &Path) -> Storage {
        let mounts = if root == Path::new("/") {
            Some(std::fs::read_to_string("/proc/mounts").unwrap_or_default())
        } else {
            None
        };
        Self::with_mounts(root, mounts.as_deref())
    }

    /// With no mount table, a folder existing is enough to count as a drive.
    fn with_mounts(root: &Path, mounts: Option<&str>) -> Storage {
        let mut wanted: Vec<(String, String, String)> = (0..6)
            .map(|n| (format!("USB drive {n}"), format!("/media/usb{n}"), format!("../usb{n}/")))
            .collect();
        wanted.push(("Network".into(), "/media/network".into(), "../network/".into()));
        wanted.push(("Network (CIFS)".into(), "/media/fat/cifs".into(), "cifs/".into()));
        wanted.push(("SD card".into(), "/media/fat".into(), String::new()));

        let drives = wanted
            .into_iter()
            .filter_map(|(label, mount, main_prefix)| {
                let path = root.join(&mount[1..]);
                let fs = mounts.map(|m| {
                    m.lines().rev().find_map(|l| {
                        let mut f = l.split(' ').skip(1);
                        (f.next() == Some(mount.as_str())).then(|| f.next().unwrap_or("").to_string())
                    })
                });
                // An unmounted /media/usbN is a folder on the root image, not a drive.
                let present = match &fs {
                    Some(fs) => fs.is_some() || mount == "/media/fat",
                    None => true,
                };
                (present && path.is_dir()).then(|| Drive {
                    label,
                    path,
                    main_prefix,
                    fat32: matches!(fs, Some(Some(ref t)) if t == "vfat" || t == "msdos"),
                })
            })
            .collect();
        Storage { root: root.to_path_buf(), drives }
    }

    pub fn fat(&self) -> PathBuf {
        self.root.join("media/fat")
    }

    /// DiskFetch's own folder, next to the other tools' settings.
    pub fn config_dir(&self) -> PathBuf {
        self.fat().join("Scripts/.config/diskfetch")
    }

    /// The folder Main will use for a core, if any exists yet.
    pub fn home(&self, core_name: &str) -> Option<Home> {
        self.drives.iter().enumerate().find_map(|(drive, d)| {
            [d.path.clone(), d.path.join(GAMES)]
                .iter()
                .find_map(|dir| find_dir(dir, core_name))
                .map(|path| Home { drive, path })
        })
    }

    /// Where files for a core go on a drive; reuses an existing folder whatever its case.
    pub fn target(&self, drive: usize, core_name: &str) -> PathBuf {
        let d = &self.drives[drive].path;
        let games = find_dir(d, GAMES).unwrap_or_else(|| d.join(GAMES));
        find_dir(d, core_name)
            .or_else(|| find_dir(&games, core_name))
            .unwrap_or_else(|| games.join(core_name))
    }

    /// A path the way Main stores it, relative to /media/fat.
    pub fn main_path(&self, path: &Path) -> Option<String> {
        self.drives.iter().find_map(|d| {
            let rest = path.strip_prefix(&d.path).ok()?;
            Some(format!("{}{}", d.main_prefix, rest.to_str()?))
        })
    }

    /// Files Main would stop finding if the core's home moved to `new_drive`.
    /// Empty when the home doesn't move.
    pub fn hidden_by_move(&self, core_name: &str, new_drive: usize) -> Vec<PathBuf> {
        let Some(home) = self.home(core_name) else { return vec![] };
        if new_drive >= home.drive {
            return vec![];
        }
        let nvr = format!("{}.nvr", core_name.to_lowercase());
        let mut files: Vec<PathBuf> = std::fs::read_dir(&home.path)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let n = p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
                p.is_file() && !n.starts_with('.') && (n.ends_with(".rom") || n == nvr)
            })
            .collect();
        files.sort();
        files
    }
}

fn find_dir(parent: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(parent).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.is_dir() && p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
    })
}

/// Free space for the filesystem that holds `path`, which may not exist yet.
pub fn free_space(path: &Path) -> Result<u64> {
    let existing = path.ancestors().find(|p| p.exists()).context("Drive not found")?;
    let s = rustix::fs::statvfs(existing).context("Can't read free space")?;
    Ok(s.f_bavail as u64 * s.f_frsize as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn follows_main_search_order() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir_all(t.path().join("media/fat/games/MacLC")).unwrap();
        fs::create_dir_all(t.path().join("media/usb1")).unwrap();
        fs::write(t.path().join("media/fat/games/MacLC/boot0.rom"), b"x").unwrap();
        fs::write(t.path().join("media/fat/games/MacLC/mine.hda"), b"x").unwrap();
        let s = Storage::detect(t.path());
        assert_eq!(s.drives.len(), 2);
        let home = s.home("MACLC").unwrap();
        assert_eq!(s.drives[home.drive].label, "SD card");
        // Moving to USB would hide the ROM; staying put wouldn't.
        assert_eq!(s.hidden_by_move("MACLC", 0).len(), 1);
        assert!(s.hidden_by_move("MACLC", 1).is_empty());
        // Reuses the existing folder's spelling.
        assert!(s.target(1, "MACLC").ends_with("games/MacLC"));
        assert_eq!(s.main_path(&s.target(1, "MACLC").join("a.hda")).unwrap(), "games/MacLC/a.hda");
        assert_eq!(s.main_path(&s.target(0, "MACLC").join("a.hda")).unwrap(), "../usb1/games/MACLC/a.hda");
    }

    #[test]
    fn unmounted_usb_folder_is_not_a_drive_and_fat32_is_flagged() {
        let t = tempfile::tempdir().unwrap();
        for d in ["fat", "usb0", "usb1"] {
            fs::create_dir_all(t.path().join("media").join(d)).unwrap();
        }
        let m = "/dev/mmcblk0p1 /media/fat exfat rw 0 0\n/dev/sda1 /media/usb1 vfat rw 0 0\n";
        let s = Storage::with_mounts(t.path(), Some(m));
        let got: Vec<_> = s.drives.iter().map(|d| (d.label.as_str(), d.fat32)).collect();
        assert_eq!(got, [("USB drive 1", true), ("SD card", false)]);
    }
}
