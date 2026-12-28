//! Builds the database.
//!
//!   diskfetch-build cores [FOLDER]   refresh cores.json from the MiSTer wiki
//!   diskfetch-build slots [FOLDER]   refresh slots.json from the source of each core's release
//!   diskfetch-build db [FOLDER]      build db.json from the other files and archive.org
//!
//! FOLDER is a copy of the DiskDB_MiSTer repository; `../DiskDB_MiSTer` if left out.
mod confstr;
mod slots;

use anyhow::{bail, ensure, Context, Result};
use diskfetch_core::db::{Core, Db, DbFile, Download, Package, Resize, Slot, FORMAT};
use diskfetch_core::{http, resize};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const WIKI: &str = "https://raw.githubusercontent.com/wiki/MiSTer-devel/Wiki_MiSTer/Cores.md";

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct WikiCore {
    pub folder: String,
    pub name: String,
    pub repo: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Overlay {
    folder: String,
    /// Corrections to what was read from the core, by slot name.
    #[serde(default)]
    slots: BTreeMap<String, Slot>,
    /// Which release to use when a core comes in several, such as `SunSparcStation20_55mhz`.
    rbf: Option<String>,
    default_nvram: Option<String>,
    /// NVRAM file sizes the core takes, the best first.
    #[serde(default)]
    nvram_sizes: Vec<u64>,
    /// The machine doesn't start an installed system without its NVRAM.
    #[serde(default)]
    needs_nvram: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackageSrc {
    id: String,
    title: String,
    #[serde(default)]
    description: String,
    notes: Option<String>,
    /// Core folders, for disks that suit only some cores.
    #[serde(default)]
    cores: Vec<String>,
    /// Names from groups.yaml, for disks that suit every core in a group.
    #[serde(default)]
    groups: Vec<String>,
    resize: Option<ResizeSrc>,
    /// Settings to start with: core folder, then option and value as the core's menu shows them.
    #[serde(default)]
    options: BTreeMap<String, BTreeMap<String, String>>,
    /// archive.org item.
    item: String,
    files: Vec<FileSrc>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResizeSrc {
    /// Counted from 1, as `rb-cli inspect` shows under `slot`.
    partition: u32,
    /// Whole-disk sizes such as `500M`, each one tried on a MiSTer.
    sizes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileSrc {
    path: String,
    slot: Option<String>,
    #[serde(rename = "as")]
    name: Option<String>,
    #[serde(default)]
    extract: Vec<Member>,
    /// Full URLs of identical copies elsewhere.
    #[serde(default)]
    mirrors: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    member: String,
    slot: String,
    #[serde(rename = "as")]
    name: Option<String>,
}

fn main() -> Result<()> {
    let root = PathBuf::from(std::env::args().nth(2).unwrap_or_else(|| "../DiskDB_MiSTer".into()));
    ensure!(root.join("groups.yaml").is_file(), "{} isn't a DiskDB database folder", root.display());
    match std::env::args().nth(1).as_deref() {
        Some("cores") => cores(&root),
        Some("slots") => {
            let cores: Vec<WikiCore> = serde_json::from_str(&std::fs::read_to_string(root.join("cores.json"))?)?;
            let overlays: Vec<Overlay> = yaml_files(&root.join("overlays"))?.iter().map(|p| load(p)).collect::<Result<_>>()?;
            slots::refresh(&root, &cores, &overlays.into_iter().filter_map(|o| Some((o.folder, o.rbf?))).collect())
        }
        Some("db") => db(&root),
        _ => bail!("Usage: diskfetch-build cores|slots|db [FOLDER]"),
    }
}

/// Servers have bad moments; a scheduled build shouldn't fail because of one.
pub fn patiently<T>(mut get: impl FnMut() -> Result<T>) -> Result<T> {
    for wait in [2, 5, 15] {
        match get() {
            Ok(t) => return Ok(t),
            Err(e) => eprintln!("Trying again in {wait} s: {e:#}"),
        }
        std::thread::sleep(std::time::Duration::from_secs(wait));
    }
    get()
}

fn parse_wiki(text: &str) -> Result<Vec<WikiCore>> {
    let section = text.split("## Computers").nth(1).context("The wiki has no Computers section")?;
    let section = section.split("\n## ").next().unwrap_or(section);
    let mut out: Vec<WikiCore> = Vec::new();
    for line in section.lines().filter(|l| l.starts_with('|') && l.contains("](")) {
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        let parsed = (|| {
            let (name, rest) = cells.first()?.strip_prefix('[')?.split_once("](")?;
            let url = rest.split(')').next()?.split("/tree/").next()?;
            let folder = cells.get(1).filter(|f| !f.is_empty())?;
            Some(WikiCore { folder: folder.to_string(), name: name.into(), repo: url.trim_end_matches('/').into() })
        })();
        let core = parsed.with_context(|| format!("Can't read this wiki row: {line}"))?;
        ensure!(!out.iter().any(|c| c.folder == core.folder), "Folder {} is listed twice", core.folder);
        out.push(core);
    }
    Ok(out)
}

fn cores(root: &Path) -> Result<()> {
    let list = parse_wiki(&patiently(|| http::get_text(&http::agent(), WIKI))?)?;
    // A reworked wiki page should fail loudly, not empty everyone's menu.
    ensure!(list.len() >= 80, "Only {} cores found; has the wiki layout changed?", list.len());
    std::fs::write(root.join("cores.json"), serde_json::to_string_pretty(&list)? + "\n")?;
    println!("{} computer cores", list.len());
    Ok(())
}

fn yaml_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
        let p = e?.path();
        if p.is_dir() {
            out.extend(yaml_files(&p)?);
        } else if p.extension().is_some_and(|x| x == "yaml") {
            out.push(p);
        }
    }
    out.sort();
    Ok(out)
}

fn load<T: serde::de::DeserializeOwned>(p: &Path) -> Result<T> {
    serde_yaml_ng::from_str(&std::fs::read_to_string(p)?).with_context(|| p.display().to_string())
}

type Groups = BTreeMap<String, Vec<String>>;

/// The cores a package names, directly and through its groups, without repeats.
fn resolve_cores(src: &PackageSrc, groups: &Groups) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for g in &src.groups {
        let members = groups.get(g).with_context(|| {
            format!("{}: no group {g} in groups.yaml. There are: {}", src.id, groups.keys().cloned().collect::<Vec<_>>().join(", "))
        })?;
        out.extend(members.iter().filter(|m| !out.contains(m)).cloned().collect::<Vec<_>>());
    }
    for c in &src.cores {
        ensure!(!out.contains(c), "{}: {c} is already in one of its groups", src.id);
        out.push(c.clone());
    }
    Ok(out)
}

type ItemFiles = HashMap<String, (u64, String)>;

fn item_files(agent: &ureq::Agent, item: &str) -> Result<ItemFiles> {
    let v: serde_json::Value = {
        let url = format!("https://archive.org/metadata/{item}");
        serde_json::from_str(&patiently(|| http::get_text(agent, &url))?)?
    };
    let files = v["files"].as_array().with_context(|| format!("archive.org has no item {item}"))?;
    Ok(files
        .iter()
        .filter_map(|f| {
            Some((f["name"].as_str()?.into(), (f["size"].as_str()?.parse().ok()?, f["sha1"].as_str()?.into())))
        })
        .collect())
}

fn archive_url(item: &str, path: &str) -> String {
    let mut out = format!("https://archive.org/download/{item}/");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Reads parts of a remote file, so a zip's index can be read without the zip.
struct Remote<'a> {
    agent: &'a ureq::Agent,
    url: &'a str,
    size: u64,
    pos: u64,
}

impl Read for Remote<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let end = (self.pos + buf.len() as u64).min(self.size) - 1;
        let want = (end - self.pos + 1) as usize;
        let mut err = String::new();
        for wait in [0, 1, 3, 6] {
            std::thread::sleep(std::time::Duration::from_secs(wait));
            let got = self.agent.get(self.url).header("Range", format!("bytes={}-{end}", self.pos)).call();
            match got {
                Ok(r) if r.status().as_u16() == 206 => {
                    match r.into_body().into_reader().read_exact(&mut buf[..want]) {
                        Ok(()) => {
                            self.pos += want as u64;
                            return Ok(want);
                        }
                        Err(e) => err = e.to_string(),
                    }
                }
                Ok(r) => err = format!("status {}", r.status()),
                Err(e) => err = e.to_string(),
            }
        }
        Err(std::io::Error::other(format!("{}: {err}", self.url)))
    }
}

impl Seek for Remote<'_> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let p = match to {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::End(d) => self.size as i64 + d,
            SeekFrom::Current(d) => self.pos as i64 + d,
        };
        self.pos = u64::try_from(p).map_err(std::io::Error::other)?;
        Ok(self.pos)
    }
}

fn zip_sizes(agent: &ureq::Agent, url: &str, size: u64) -> Result<HashMap<String, u64>> {
    let remote = Remote { agent, url, size, pos: 0 };
    let mut z = zip::ZipArchive::new(BufReader::with_capacity(64 << 10, remote)).with_context(|| url.to_string())?;
    (0..z.len())
        .map(|i| {
            let f = z.by_index_raw(i)?;
            Ok((f.name()?.into_owned(), f.size()))
        })
        .collect()
}

fn basename(p: &str) -> String {
    p.rsplit('/').next().unwrap_or(p).to_string()
}

fn build_package(agent: &ureq::Agent, src: &PackageSrc, items: &HashMap<String, ItemFiles>, known: &HashMap<String, Download>) -> Result<Package> {
    let mut downloads = Vec::new();
    for f in &src.files {
        let (size, sha1) = items[&src.item]
            .get(&f.path)
            .with_context(|| format!("{} isn't in archive.org item {}", f.path, src.item))?
            .clone();
        let mut urls = vec![archive_url(&src.item, &f.path)];
        urls.extend(f.mirrors.iter().cloned());
        let files = match (&f.slot, f.extract.is_empty()) {
            (Some(slot), true) => vec![DbFile {
                member: String::new(),
                name: f.name.clone().unwrap_or_else(|| basename(&f.path)),
                size,
                slot: slot.clone(),
            }],
            (None, false) => {
                // Same bytes as last time means the same contents: skip the network.
                let mut sizes: HashMap<String, u64> = known
                    .get(&sha1)
                    .map(|d| d.files.iter().map(|x| (x.member.clone(), x.size)).collect())
                    .unwrap_or_default();
                if !f.extract.iter().all(|m| sizes.contains_key(&m.member)) {
                    sizes = zip_sizes(agent, &urls[0], size)?;
                }
                f.extract
                    .iter()
                    .map(|m| {
                        let size = *sizes.get(&m.member).with_context(|| {
                            format!("{} isn't in {}. It has: {:?}", m.member, f.path, sizes.keys())
                        })?;
                        let name = m.name.clone().unwrap_or_else(|| basename(&m.member));
                        Ok(DbFile { member: m.member.clone(), name, size, slot: m.slot.clone() })
                    })
                    .collect::<Result<_>>()?
            }
            _ => bail!("{}: give either `slot` or `extract`", f.path),
        };
        downloads.push(Download { urls, size, sha1, zip: f.slot.is_none(), files });
    }
    Ok(Package {
        id: src.id.clone(),
        title: src.title.clone(),
        description: src.description.clone(),
        notes: src.notes.clone(),
        cores: src.cores.clone(),
        source: None,
        resize: match &src.resize {
            Some(r) => Some(Resize { partition: r.partition, sizes: r.sizes.iter().map(|s| resize::parse(s)).collect::<Result<_>>()? }),
            None => None,
        },
        mgl: BTreeMap::new(),
        downloads,
    })
}

/// A launcher for each core a hard disk suits. DiskFetch saves what it loads; this says which core
/// to start, under which name, and the settings to begin with.
fn launchers(src: &PackageSrc, menus: &slots::Slots) -> Result<BTreeMap<String, String>> {
    for (folder, wanted) in &src.options {
        ensure!(src.cores.contains(folder), "{}: `options` for {folder}, which it isn't for", src.id);
        let menu = menus.get(folder).with_context(|| format!("{}: nothing known about {folder}", src.id))?;
        for (name, value) in wanted {
            let matches: Vec<_> = menu.options.iter().filter(|o| &o.name == name).collect();
            ensure!(matches.len() == 1, "{}: {folder} has {} options called {name}", src.id, matches.len());
            ensure!(matches[0].values.contains(value), "{}: {folder}'s {name} can be {}, not {value}", src.id, matches[0].values.join(", "));
        }
    }
    if !src.files.iter().any(|f| f.slot.as_deref() == Some("disk0") || f.extract.iter().any(|m| m.slot == "disk0")) {
        return Ok(BTreeMap::new());
    }
    src.cores
        .iter()
        .map(|folder| {
            let menu = menus.get(folder).with_context(|| format!("{}: nothing known about {folder}", src.id))?;
            let setname = if src.cores.len() == 1 { src.id.clone() } else { format!("{}-{}", src.id, folder.to_lowercase()) };
            // Leaves DiskFetch room to number copies.
            ensure!(setname.len() <= 28, "{}: {setname} is too long for a launcher; use an id of up to {} letters", src.id, src.id.len() + 28 - setname.len());
            let options: String = src
                .options
                .get(folder)
                .into_iter()
                .flatten()
                .map(|(n, v)| format!("\t<option name=\"{}\" value=\"{}\" default=\"1\"/>\n", xml(n), xml(v)))
                .collect();
            let mgl = format!(
                "<mistergamedescription>\n\t<rbf>_Computer/{}</rbf>\n\t<setname same_dir=\"1\">{}</setname>\n{options}</mistergamedescription>\n",
                xml(&menu.rbf),
                xml(&setname)
            );
            Ok((folder.clone(), mgl))
        })
        .collect()
}

fn xml(t: &str) -> String {
    t.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;")
}

/// The launchers as files too, to look at or use without DiskFetch's list.
fn write_launchers(root: &Path, db: &Db) -> Result<usize> {
    let dir = root.join("mgl");
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir)?;
    }
    let mut n = 0;
    for p in &db.packages {
        for (folder, mgl) in &p.mgl {
            std::fs::create_dir_all(dir.join(folder))?;
            std::fs::write(dir.join(folder).join(format!("{}.mgl", p.id)), mgl)?;
            n += 1;
        }
    }
    Ok(n)
}

struct NvramRule {
    sizes: Vec<u64>,
    needed: bool,
}

/// NVRAM belongs to a machine, not to a disk: it has to fit the core, and one file can't suit two.
fn check_nvram(p: &Package, core: &Core, rule: &NvramRule, warnings: &mut Vec<String>) -> Result<()> {
    let Some(f) = p.files().find(|f| f.slot == "nvram") else {
        if rule.needed && p.files().any(|f| f.slot == "disk0") {
            ensure!(core.default_nvram.is_some(), "{}: {} needs an NVRAM file with every disk", p.id, core.folder);
            warnings.push(format!("{}: no NVRAM file of its own, so it gets {}'s blank one", p.id, core.folder));
        }
        return Ok(());
    };
    ensure!(
        p.cores.len() == 1,
        "{}: an NVRAM file fits one kind of machine, and this is for {}. Leave it out: each core adds its own",
        p.id,
        p.cores.join(", ")
    );
    if let Some(best) = rule.sizes.first() {
        ensure!(rule.sizes.contains(&f.size), "{}: {} is {} bytes; {} takes {:?}", p.id, f.name, f.size, core.folder, rule.sizes);
        if f.size != *best {
            warnings.push(format!("{}: {} is the older {}-byte kind; save it again as {best} bytes", p.id, f.name, f.size));
        }
    }
    Ok(())
}

fn check(db: &Db, nvram: &HashMap<String, NvramRule>) -> Result<()> {
    let mut warnings = Vec::new();
    let mut ids = HashSet::new();
    for p in &db.packages {
        ensure!(ids.insert(&p.id), "{} is used twice", p.id);
        ensure!(!p.cores.is_empty(), "{} lists no cores", p.id);
        if let Some(r) = &p.resize {
            let disk = p.files().find(|f| f.slot == "disk0").with_context(|| format!("{}: only a hard disk can be resized", p.id))?;
            ensure!(r.partition > 0 && !r.sizes.is_empty(), "{}: `resize` needs a partition and sizes", p.id);
            ensure!(r.sizes.iter().all(|s| *s > disk.size), "{}: every size has to be bigger than the disk", p.id);
        }
        let mut names = HashSet::new();
        for f in p.files() {
            ensure!(names.insert(f.name.to_lowercase()), "{}: two files called {}", p.id, f.name);
        }
        for c in &p.cores {
            let core = db.core(c).filter(|k| &k.folder == c).with_context(|| format!("{}: no core {c}", p.id))?;
            for f in p.files() {
                let slot = core.slots.get(&f.slot).with_context(|| format!("{}: {c} has no {} slot", p.id, f.slot))?;
                ensure!(slot.fit(&f.name).is_some(), "{}: {c} can't open {} in {} (it takes {})", p.id, f.name, f.slot, slot.ext.join(", "));
            }
            if let Some(rule) = nvram.get(c) {
                check_nvram(p, core, rule, &mut warnings)?;
            }
        }
    }
    warnings.sort();
    warnings.dedup();
    warnings.iter().for_each(|w| eprintln!("Note: {w}"));
    Ok(())
}

fn db(root: &Path) -> Result<()> {
    let agent = http::agent();
    let out = root.join("db.json");
    let mut known: HashMap<String, Download> = HashMap::new();
    if let Some(old) = std::fs::read_to_string(&out).ok().and_then(|t| Db::parse(&t).ok()) {
        for d in old.packages.into_iter().flat_map(|p| p.downloads) {
            known.insert(d.sha1.clone(), d);
        }
    }

    let wiki: Vec<WikiCore> = serde_json::from_str(&std::fs::read_to_string(root.join("cores.json"))?)?;
    let menus = slots::load(root)?;
    // The wiki can name a core before MiSTer ships it; it appears here once it's official.
    let official = |f: &str| menus.get(f).is_some_and(|m| m.official);
    let waiting: Vec<String> = wiki.iter().filter(|c| !official(&c.folder)).map(|c| c.folder.clone()).collect();
    if !waiting.is_empty() {
        eprintln!("Note: not in MiSTer's distribution, so left out: {}", waiting.join(", "));
    }
    let mut cores: Vec<Core> = wiki
        .into_iter()
        .filter(|c| official(&c.folder))
        .map(|c| {
            let m = menus.get(&c.folder);
            Core {
                core_name: m.map(|m| m.core_name.clone()),
                slots: m.map(|m| m.slots.clone()).unwrap_or_default(),
                folder: c.folder,
                name: c.name,
                repo: c.repo,
                default_nvram: None,
            }
        })
        .collect();
    let mut nvram = HashMap::new();
    for p in yaml_files(&root.join("overlays"))? {
        let o: Overlay = load(&p)?;
        if waiting.contains(&o.folder) {
            continue;
        }
        let core = cores
            .iter_mut()
            .find(|c| c.folder == o.folder)
            .with_context(|| format!("{}: the wiki has no folder {}", p.display(), o.folder))?;
        nvram.insert(o.folder, NvramRule { sizes: o.nvram_sizes, needed: o.needs_nvram });
        core.slots.extend(o.slots);
        // Released cores can lack a slot their newest source has.
        if let Some(url) = o.default_nvram.filter(|_| core.slots.contains_key("nvram")) {
            let data = patiently(|| {
                let r = agent.get(&url).call()?;
                ensure!(r.status().as_u16() == 200, "{url}: {}", r.status());
                let mut data = Vec::new();
                r.into_body().into_reader().take(1 << 20).read_to_end(&mut data)?;
                Ok(data)
            })?;
            let size = data.len() as u64;
            let file = DbFile { member: String::new(), name: basename(&url), size, slot: "nvram".into() };
            core.default_nvram =
                Some(Download { urls: vec![url], size, sha1: http::hex(&Sha1::digest(&data)), zip: false, files: vec![file] });
        }
    }

    let mut groups: Groups = load(&root.join("groups.yaml"))?;
    groups.values_mut().for_each(|g| g.retain(|m| !waiting.contains(m)));
    for (g, members) in &groups {
        for m in members {
            ensure!(cores.iter().any(|c| &c.folder == m && !c.slots.is_empty()), "Group {g}: nothing is known about {m}'s slots; run `diskfetch-build slots`");
        }
    }
    let mut sources: Vec<PackageSrc> = yaml_files(&root.join("packages"))?.iter().map(|p| load(p)).collect::<Result<_>>()?;
    for s in &mut sources {
        s.cores = resolve_cores(s, &groups)?;
        s.cores.retain(|c| !waiting.contains(c));
        s.options.retain(|c, _| !waiting.contains(c));
    }
    // A disk for nothing but waiting cores waits with them.
    sources.retain(|s| !s.cores.is_empty());
    let mut items = HashMap::new();
    for s in &sources {
        if !items.contains_key(&s.item) {
            items.insert(s.item.clone(), item_files(&agent, &s.item)?);
        }
    }
    // A few at a time: quick, and polite to archive.org.
    let queue = Mutex::new(sources.iter().enumerate());
    let done = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let Some((i, src)) = queue.lock().unwrap().next() else { break };
                let r = build_package(&agent, src, &items, &known)
                    .and_then(|p| Ok(Package { mgl: launchers(src, &menus)?, ..p }))
                    .with_context(|| src.id.clone());
                done.lock().unwrap().push((i, r));
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by_key(|(i, _)| *i);
    let packages = done.into_iter().map(|(_, r)| r).collect::<Result<Vec<_>>>()?;

    let db = Db { v: FORMAT, cores, packages };
    check(&db, &nvram)?;
    let text = serde_json::to_string_pretty(&db)? + "\n";
    Db::parse(&text)?;
    std::fs::write(&out, text)?;
    let launchers = write_launchers(root, &db)?;
    println!("{} cores, {} packages, {launchers} launchers", db.cores.len(), db.packages.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_wiki_rows() {
        let t = "## Computers\n|Core| Home|\n|:---|:---|\n| [A (x)](https://github.com/o/A_MiSTer/tree/main) |A| No | |\n\
                 | [TK](https://github.com/o/TK) | TK2000 | No ||\n## Consoles\n| [N](https://x/N) |N| No | |\n";
        let c = parse_wiki(t).unwrap();
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].name.as_str(), c[0].repo.as_str()), ("A (x)", "https://github.com/o/A_MiSTer"));
        assert_eq!(c[1].folder, "TK2000");
    }
    #[test]
    fn groups_expand_and_mistakes_are_named() {
        let groups: Groups = serde_yaml_ng::from_str("mac: [A, B]\nmono: [B, C]").unwrap();
        let get = |cores: &str| {
            let src = serde_yaml_ng::from_str(&format!("{{id: x, title: t, item: i, files: [], {cores}}}")).unwrap();
            resolve_cores(&src, &groups).map_err(|e| e.to_string())
        };
        assert_eq!(get("groups: [mac, mono], cores: [D]").unwrap(), ["A", "B", "C", "D"]);
        assert!(get("groups: [mca]").unwrap_err().contains("There are: mac, mono"));
        assert!(get("groups: [mac], cores: [A]").unwrap_err().contains("already"));
    }
    #[test]
    fn escapes_urls() {
        assert_eq!(archive_url("i", "a b/c&d.zip"), "https://archive.org/download/i/a%20b/c%26d.zip");
    }
}
