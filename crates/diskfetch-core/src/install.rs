//! Planning and carrying out an install.
use crate::db::{Core, Download, Kind, Package};
use crate::memory::{self, Memory};
use crate::progress::{human, Phase, Progress};
use crate::state::{Install, InstalledFile, State};
use crate::storage::{free_space, Storage};
use crate::{http, names, resize, speed};
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Left free so a full card doesn't break the core's own saves.
const MARGIN: u64 = 32 << 20;
const FAT32_MAX: u64 = u32::MAX as u64;

#[derive(Debug, Clone)]
pub struct Plan {
    pub package: String,
    pub core: String,
    pub dir: PathBuf,
    downloads: Vec<Download>,
    /// Final filename for each file, in the same order as `downloads`' files.
    pub files: Vec<InstalledFile>,
    replace: bool,
    fat32: bool,
    memory: Option<Memory>,
    /// Partition and new size for the main disk.
    grow: Option<(u32, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub download: u64,
    pub installed: u64,
    /// Everything that gets written to the drive, which is what takes the time.
    pub written: u64,
    /// Most space used at any moment, including the margin.
    pub peak: u64,
    pub free: u64,
}

impl Space {
    pub fn fits(&self) -> bool {
        self.peak <= self.free
    }
}

impl Plan {
    /// `name` is the filename (without extension) for a renamed copy; `None` keeps the published names.
    pub fn new(core: &Core, package: &Package, storage: &Storage, drive: usize, name: Option<&str>) -> Result<Plan> {
        let mut plan = Self::build(core, package, storage.target(drive, core.core_name()), name)?;
        plan.fat32 = storage.drives[drive].fat32;
        if let Some(f) = plan.files.iter().find(|f| names::exists(&plan.dir, &f.name)) {
            bail!("{} already exists there. Choose another name.", f.name);
        }
        plan.check_file_sizes()?;
        Ok(plan)
    }

    /// Puts the original files back over an existing install.
    pub fn reset(core: &Core, package: &Package, storage: &Storage, install: &Install) -> Result<Plan> {
        let (stem, _) = names::split(install.title());
        let mut plan = Self::build(core, package, install.dir.clone(), Some(stem))?;
        // Keep the exact names this copy already has, slot by slot.
        for f in &mut plan.files {
            if let Some(old) = install.files.iter().find(|o| o.slot == f.slot) {
                f.name = old.name.clone();
            }
        }
        for f in &plan.files {
            if !install.files.contains(f) && names::exists(&plan.dir, &f.name) {
                bail!("{} already exists and isn't part of this copy.", f.name);
            }
        }
        plan.replace = true;
        plan.fat32 = storage.drives.iter().any(|d| install.dir.starts_with(&d.path) && d.fat32);
        // The same size as before, as long as it's still offered.
        plan.with_size(package, install.size.filter(|s| package.resize.as_ref().is_some_and(|r| r.sizes.contains(s))))
    }

    /// Makes the main disk bigger than published. `None` leaves it alone.
    pub fn with_size(mut self, package: &Package, size: Option<u64>) -> Result<Plan> {
        self.grow = match (size, &package.resize) {
            (None, _) => None,
            (Some(s), Some(r)) if r.sizes.contains(&s) => Some((r.partition, s)),
            (Some(_), Some(r)) => {
                bail!("This disk comes in {}", r.sizes.iter().map(|s| resize::label(*s)).collect::<Vec<_>>().join(", "))
            }
            (Some(_), None) => bail!("This disk can't be made bigger"),
        };
        self.check_file_sizes()?;
        Ok(self)
    }

    fn grown(&self, f: &crate::db::DbFile) -> Option<(u32, u64)> {
        self.grow.filter(|_| f.slot == "disk0")
    }

    fn final_size(&self, f: &crate::db::DbFile) -> u64 {
        self.grown(f).map_or(f.size, |(_, s)| s)
    }

    fn build(core: &Core, package: &Package, dir: PathBuf, name: Option<&str>) -> Result<Plan> {
        let mut downloads = package.downloads.clone();
        // A disk with no NVRAM of its own gets a private copy of the core's default,
        // so two systems never share settings.
        let has_nvram = package.files().any(|f| f.slot == "nvram");
        let has_disk = package.files().any(|f| f.slot == "disk0");
        let mut default_nvram = false;
        if let (Some(nv), true, false) = (&core.default_nvram, has_disk, has_nvram) {
            downloads.push(nv.clone());
            default_nvram = true;
        }
        let main = package.files().next().context("This package has no files")?;
        let main_stem = names::split(&main.name).0.to_string();
        let stem = name.unwrap_or(&main_stem);

        let mut files: Vec<InstalledFile> = Vec::new();
        for f in downloads.iter().flat_map(|d| &d.files) {
            let ext = names::split(&f.name).1;
            // An added list can disagree with the core about a file; then the published name stays.
            let mut out = core.slots.get(&f.slot).and_then(|s| s.fit(&f.name)).unwrap_or_else(|| f.name.clone());
            let ext = if out == f.name { ext.to_string() } else { names::split(&out).1.to_string() };
            if name.is_some() || (default_nvram && f.slot == "nvram") {
                out = names::join(stem, &ext);
                if files.iter().any(|o| o.name.eq_ignore_ascii_case(&out)) {
                    out = names::join(&format!("{stem} ({})", f.slot), &ext);
                }
            }
            names::validate(&out)?;
            files.push(InstalledFile { name: out, slot: f.slot.clone() });
        }
        Ok(Plan { package: package.id.clone(), core: core.folder.clone(), dir, downloads, files, replace: false, fat32: false, memory: memory::detect(), grow: None })
    }

    fn check_file_sizes(&self) -> Result<()> {
        let too_big = self.downloads.iter().any(|d| d.size > FAT32_MAX || d.files.iter().any(|f| self.final_size(f) > FAT32_MAX));
        if self.fat32 && too_big {
            bail!("This drive is FAT32, which can't hold files of 4 GB or more. Use an exFAT drive.");
        }
        Ok(())
    }

    pub fn with_memory(mut self, memory: Option<Memory>) -> Plan {
        self.memory = memory;
        self
    }

    /// Where to keep this zip in memory, if it fits. One already started on the drive stays there.
    fn in_memory(&self, d: &Download) -> Option<PathBuf> {
        let m = self.memory.as_ref()?;
        // Making a disk bigger there takes room for the original and the files copied from it.
        let work: u64 = d.files.iter().filter(|f| self.grown(f).is_some()).map(|f| 2 * f.size).sum();
        (d.zip && d.size + work <= m.limit && !self.part(d).exists()).then(|| m.dir.join(format!("{}.part", d.sha1.to_lowercase())))
    }

    fn work_dir(&self) -> PathBuf {
        self.dir.join(".diskfetch")
    }

    fn part(&self, d: &Download) -> PathBuf {
        self.work_dir().join(format!("{}.part", d.sha1.to_lowercase()))
    }

    pub fn space(&self) -> Result<Space> {
        let (mut kept, mut peak, mut partial, mut written) = (0, 0, 0, 0);
        for d in &self.downloads {
            let out: u64 = d.files.iter().map(|f| self.final_size(f)).sum();
            // The zip and what comes out of it exist together until extraction succeeds.
            let on_drive = self.in_memory(d).is_none();
            let zip = if d.zip && on_drive { d.size } else { 0 };
            // Without the memory for it, the original is on the drive beside the bigger copy.
            let original = d.files.iter().filter(|f| on_drive && self.grown(f).is_some()).map(|f| f.size).sum::<u64>();
            peak = peak.max(kept + zip + original + out);
            kept += out;
            let have = self.part(d).metadata().map(|m| m.len()).unwrap_or(0).min(d.size);
            partial += have;
            written += (zip + original + out).saturating_sub(have);
        }
        Ok(Space {
            download: self.downloads.iter().map(|d| d.size).sum::<u64>() - partial,
            installed: kept,
            written,
            peak: peak.saturating_sub(partial) + MARGIN,
            free: free_space(&self.dir)?,
        })
    }

    /// Downloads, verifies, extracts, then records the install.
    pub fn run(&self, storage: &Storage, agent: &ureq::Agent, progress: &Progress) -> Result<Install> {
        let space = self.space()?;
        if !space.fits() {
            bail!("Not enough space: {} needed, {} free", human(space.peak), human(space.free));
        }
        std::fs::create_dir_all(self.work_dir()).with_context(|| format!("Can't create {}", self.dir.display()))?;

        let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
        let result = self.fetch_all(storage, agent, progress, &mut staged);
        if let Some(m) = &self.memory {
            let _ = std::fs::remove_dir_all(&m.dir);
        }
        if let Err(e) = result {
            // Keep partial downloads so the next try resumes; drop half-made images.
            for (tmp, _) in &staged {
                let _ = std::fs::remove_file(tmp);
            }
            let _ = std::fs::remove_dir(self.work_dir());
            return Err(e);
        }
        // Everything is complete: only now touch the final names.
        for (tmp, out) in &staged {
            if !self.replace && names::exists(&self.dir, &out.file_name().unwrap_or_default().to_string_lossy()) {
                bail!("{} appeared while downloading; nothing was replaced", out.display());
            }
            std::fs::rename(tmp, out).with_context(|| format!("Can't create {}", out.display()))?;
        }
        let _ = std::fs::remove_dir(self.work_dir());

        let install = Install {
            package: self.package.clone(),
            core: self.core.clone(),
            dir: self.dir.clone(),
            files: self.files.clone(),
            size: self.grow.map(|(_, s)| s),
            launcher: None,
        };
        let mut state = State::load(storage)?;
        state.record(install.clone());
        state.save(storage)?;
        Ok(install)
    }

    fn fetch_all(&self, storage: &Storage, agent: &ureq::Agent, progress: &Progress, staged: &mut Vec<(PathBuf, PathBuf)>) -> Result<()> {
        let mut names = self.files.iter();
        for d in &self.downloads {
            let memory = self.in_memory(d);
            let part = memory.clone().unwrap_or_else(|| self.part(d));
            if let Some(dir) = memory.as_ref().and_then(|p| p.parent()) {
                // Whatever an earlier run left behind is only taking up memory.
                let _ = std::fs::remove_dir_all(dir);
                std::fs::create_dir_all(dir)?;
            }
            let outs: Vec<PathBuf> = names.by_ref().take(d.files.len()).map(|f| self.dir.join(&f.name)).collect();
            let label = d.urls.first().and_then(|u| u.rsplit('/').next()).unwrap_or("file").replace("%20", " ");
            if let Err(e) = http::download(agent, &d.urls, d.size, &d.sha1, &part, &label, progress) {
                if memory.is_some() {
                    let _ = keep(&part, &self.part(d), &label, progress);
                }
                return Err(e);
            }
            for (i, (f, out)) in d.files.iter().zip(&outs).enumerate() {
                let tmp = self.work_dir().join(format!("{}.{i}.new", d.sha1.to_lowercase()));
                staged.push((tmp.clone(), out.clone()));
                let shown = out.file_name().unwrap_or_default().to_string_lossy().into_owned();
                if let Some((partition, size)) = self.grown(f) {
                    let work = part.parent().context("No work folder")?.to_path_buf();
                    let original = work.join("original");
                    let made = (|| {
                        if d.zip {
                            extract(&part, &f.member, f.size, &original, &shown, progress)?;
                        } else {
                            std::fs::rename(&part, &original)?;
                        }
                        progress.check()?;
                        progress.start(Phase::Resizing, &shown, 0, 0);
                        if memory.is_none() {
                            return resize::grow(&original, &tmp, partition, size);
                        }
                        // Sparse in memory, then onto the drive in one go.
                        let bigger = work.join("bigger");
                        resize::grow(&original, &bigger, partition, size)?;
                        std::fs::remove_file(&original)?;
                        let start = Instant::now();
                        write_out(&bigger, &tmp, size, &shown, progress)?;
                        speed::learn(storage, &self.dir, size, start.elapsed());
                        std::fs::remove_file(&bigger)?;
                        Ok(())
                    })();
                    let _ = std::fs::remove_file(&original);
                    made?;
                } else if d.zip {
                    let start = Instant::now();
                    extract(&part, &f.member, f.size, &tmp, &shown, progress)?;
                    speed::learn(storage, &self.dir, f.size, start.elapsed());
                } else {
                    std::fs::rename(&part, &tmp)?;
                }
            }
            if d.zip {
                std::fs::remove_file(&part)?;
            }
        }
        Ok(())
    }
}

fn write_out(from: &Path, to: &Path, size: u64, label: &str, progress: &Progress) -> Result<()> {
    progress.start(Phase::Writing, label, 0, size);
    let (mut src, mut dst) = (File::open(from)?, File::create(to)?);
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0;
    while done < size {
        progress.check()?;
        let n = (buf.len() as u64).min(size - done) as usize;
        src.read_exact(&mut buf[..n])?;
        dst.write_all(&buf[..n]).context("Can't write to the drive")?;
        done += n as u64;
        progress.add(n as u64);
    }
    dst.sync_all()?;
    Ok(())
}

/// Moves an unfinished download from memory to the drive, so it can be continued another day.
fn keep(from: &Path, to: &Path, label: &str, progress: &Progress) -> Result<()> {
    let size = from.metadata()?.len();
    if size == 0 {
        return Ok(());
    }
    progress.start(Phase::Saving, label, 0, size);
    let (mut src, mut dst) = (File::open(from)?, File::create(to)?);
    let mut buf = vec![0u8; 1 << 20];
    let copied = (|| -> Result<bool> {
        loop {
            if progress.discarded() {
                return Ok(false);
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                return Ok(true);
            }
            dst.write_all(&buf[..n])?;
            progress.add(n as u64);
        }
    })();
    if !matches!(copied, Ok(true)) {
        std::fs::remove_file(to)?;
    }
    copied.map(|_| ())
}

fn extract(zip: &Path, member: &str, size: u64, out: &Path, label: &str, progress: &Progress) -> Result<()> {
    progress.start(Phase::Extracting, label, 0, size);
    let mut archive = zip::ZipArchive::new(BufReader::with_capacity(256 << 10, File::open(zip)?))
        .context("The download isn't a readable zip")?;
    let mut src = archive.by_name(member).with_context(|| format!("{member} is missing from the zip"))?;
    if src.size() != size {
        bail!("{member} isn't the expected size");
    }
    let mut dst = File::create(out)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        progress.check()?;
        let mut n = 0;
        // Fill the buffer: small writes are slow on SD cards.
        while n < buf.len() {
            // The zip reader checks the CRC when it reaches the end.
            match src.read(&mut buf[n..]).with_context(|| format!("{member} is damaged"))? {
                0 => break,
                k => n += k,
            }
        }
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > size {
            bail!("{member} is larger than expected");
        }
        dst.write_all(&buf[..n]).context("Can't write to the drive")?;
        progress.add(n as u64);
    }
    if done != size {
        bail!("{member} is shorter than expected");
    }
    dst.sync_all()?;
    Ok(())
}

/// The names a package's files get on this core when nobody chooses another.
pub fn published_names(core: &Core, package: &Package) -> Vec<String> {
    Plan::build(core, package, PathBuf::new(), None).map(|p| p.files.into_iter().map(|f| f.name).collect()).unwrap_or_default()
}

/// A free name such as `System 7.5 (2)` for another copy.
pub fn suggest_name(core: &Core, package: &Package, dir: &Path) -> String {
    let main = published_names(core, package).into_iter().next().unwrap_or("Copy".into());
    let (stem, ext) = names::split(&main);
    (2..)
        .map(|n| format!("{stem} ({n})"))
        .find(|s| !names::exists(dir, &names::join(s, ext)))
        .unwrap()
}

/// Accepts `name` or `name.ext` typed by the user, returning just the stem.
pub fn typed_stem(package: &Package, typed: &str) -> String {
    let typed = typed.trim();
    let main = package.files().next().map(|f| f.name.as_str()).unwrap_or("");
    let (stem, e) = names::split(typed);
    if !e.is_empty() && e.eq_ignore_ascii_case(names::split(main).1) { stem.to_string() } else { typed.to_string() }
}

pub fn remove(storage: &Storage, core: &Core, install: &Install) -> Result<()> {
    crate::mount::unmount(storage, core, install)?;
    if let Some(l) = &install.launcher {
        crate::launch::remove(storage, l)?;
    }
    for f in &install.files {
        match std::fs::remove_file(install.dir.join(&f.name)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    let mut state = State::load(storage)?;
    state.forget(install);
    state.save(storage)
}

/// Copies ROMs to a core's new home without replacing anything there.
pub fn copy_hidden(files: &[PathBuf], dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    for f in files {
        let name = f.file_name().context("Bad filename")?;
        if !names::exists(dir, &name.to_string_lossy()) {
            std::fs::copy(f, dir.join(name)).with_context(|| format!("Can't copy {}", f.display()))?;
        }
    }
    Ok(())
}

/// What a package holds, for lists: "Hard disk + NVRAM".
pub fn contents(core: &Core, package: &Package) -> String {
    let mut kinds: Vec<Kind> = Vec::new();
    for f in package.files() {
        if let Some(s) = core.slots.get(&f.slot) {
            if !kinds.contains(&s.kind) {
                kinds.push(s.kind);
            }
        }
    }
    kinds.iter().map(|k| k.label()).collect::<Vec<_>>().join(" + ")
}
