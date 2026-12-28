//! Finds out what each core's menu offers, from the source its newest release was built from.
//!
//! A release is traced to the commit that added it, because the newest source is often ahead of
//! what people run. The result is kept in `slots.json`, and a core is only read again when
//! MiSTer's distribution no longer has the release it was read from.
use crate::confstr::{self, Menu, MenuOption};
use crate::{patiently, WikiCore};
use anyhow::{ensure, Context, Result};
use diskfetch_core::db::Slot;
use diskfetch_core::http;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;

pub type Slots = BTreeMap<String, CoreMenu>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CoreMenu {
    pub release: String,
    pub commit: String,
    pub source: String,
    /// The start of the release's name, which is how a launcher asks for it.
    pub rbf: String,
    pub core_name: String,
    pub slots: BTreeMap<String, Slot>,
    pub options: Vec<MenuOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unclear: Vec<String>,
    /// Whether MiSTer's distribution has it. Only those are offered.
    #[serde(default)]
    pub official: bool,
}

pub fn load(root: &Path) -> Result<Slots> {
    match std::fs::read_to_string(root.join("slots.json")) {
        Ok(t) => serde_json::from_str(&t).context("slots.json is damaged"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Slots::new()),
        Err(e) => Err(e.into()),
    }
}

struct GitHub {
    agent: http::Agent,
    token: Option<String>,
}

impl GitHub {
    fn get(&self, path: &str) -> Result<Option<serde_json::Value>> {
        patiently(|| {
            let mut req = self.agent.get(format!("https://api.github.com/repos/MiSTer-devel/{path}"));
            if let Some(t) = &self.token {
                req = req.header("Authorization", format!("Bearer {t}"));
            }
            let mut r = req.call()?;
            if r.status().as_u16() == 404 {
                return Ok(None);
            }
            ensure!(r.status().as_u16() == 200, "GitHub answered {} for {path}", r.status());
            Ok(Some(serde_json::from_str(&r.body_mut().with_config().limit(64 << 20).read_to_string()?)?))
        })
    }

    fn names(&self, path: &str) -> Result<Vec<String>> {
        let v = self.get(path)?.unwrap_or_default();
        Ok(v.as_array().into_iter().flatten().filter_map(|f| f["name"].as_str().map(String::from)).collect())
    }
}

/// `MacLC_20261115.rbf` into `MacLC` and the date.
fn split_release(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_suffix(".rbf").or_else(|| name.strip_suffix(".RBF"))?;
    let (rbf, date) = stem.rsplit_once('_')?;
    (date.len() >= 8 && date.is_char_boundary(8) && date[..8].bytes().all(|b| b.is_ascii_digit())).then_some((rbf, date))
}

pub fn refresh(root: &Path, cores: &[WikiCore], preferred: &HashMap<String, String>) -> Result<()> {
    let token = ["GH_TOKEN", "GITHUB_TOKEN"].iter().find_map(|v| std::env::var(v).ok()).filter(|t| !t.is_empty());
    let hub = GitHub { agent: http::agent(), token };
    let released = hub.names("Distribution_MiSTer/contents/_Computer")?;
    ensure!(released.len() >= 60, "Only {} computer cores in the distribution; has it moved?", released.len());
    let old = load(root)?;
    let todo: Vec<&WikiCore> = cores
        .iter()
        .filter(|c| {
            old.get(&c.folder).is_none_or(|o| {
                !released.contains(&o.release) || preferred.get(&c.folder).is_some_and(|p| *p != o.rbf)
            })
        })
        .collect();
    let queue = Mutex::new(todo.iter());
    let out = Mutex::new(old.clone());
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| loop {
                let Some(c) = queue.lock().unwrap().next() else { break };
                match read_core(&hub, c, &released, preferred.get(&c.folder)) {
                    Ok(m) => {
                        out.lock().unwrap().insert(c.folder.clone(), m);
                    }
                    // The last good reading stays; `db` complains if a disk needs one that's missing.
                    Err(e) => eprintln!("Note: {}: {e:#}", c.folder),
                }
            });
        }
    });
    let mut out = out.into_inner().unwrap();
    out.retain(|f, _| cores.iter().any(|c| &c.folder == f));
    for (f, m) in &mut out {
        m.official = is_official(&m.rbf, &released);
        if old.get(f).is_some_and(|o| o.official != m.official) {
            println!("{f}: {} MiSTer's distribution", if m.official { "now in" } else { "no longer in" });
        }
    }
    for (f, new) in &out {
        if let Some(o) = old.get(f).filter(|o| o.slots != new.slots) {
            println!("{f}: slots changed between {} and {}", o.release, new.release);
        }
    }
    std::fs::write(root.join("slots.json"), serde_json::to_string_pretty(&out)? + "\n")?;
    println!("{} of {} cores known, {} read just now", out.len(), cores.len(), todo.len());
    Ok(())
}

fn is_official(rbf: &str, released: &[String]) -> bool {
    released.iter().filter_map(|r| split_release(r)).any(|(r, _)| r.eq_ignore_ascii_case(rbf))
}

fn read_core(hub: &GitHub, core: &WikiCore, released: &[String], preferred: Option<&String>) -> Result<CoreMenu> {
    let repo = core.repo.rsplit('/').next().context("No repository")?;
    let mut newest: BTreeMap<String, (String, String)> = BTreeMap::new();
    for name in hub.names(&format!("{repo}/contents/releases"))? {
        if let Some((rbf, date)) = split_release(&name) {
            let e = newest.entry(rbf.to_string()).or_default();
            if date > e.0.as_str() {
                *e = (date.to_string(), name.clone());
            }
        }
    }
    // What people get is the distribution's release, even if the repository already has a newer one.
    for name in released {
        if let Some((rbf, date)) = split_release(name) {
            if let Some(e) = newest.get_mut(rbf) {
                *e = (date.to_string(), name.clone());
            }
        }
    }
    ensure!(!newest.is_empty(), "no releases found");
    let mut found = Vec::new();
    let mut sources: HashMap<(String, String), String> = HashMap::new();
    // Still worth listing without a menu we can read; it just can't have disks.
    let unread = newest
        .iter()
        .min_by_key(|(rbf, (_, r))| (!released.contains(r), !rbf.eq_ignore_ascii_case(&core.folder)))
        .map(|(rbf, (_, r))| (rbf.clone(), r.clone()));
    for (rbf, (_, release)) in newest {
        let commits = hub.get(&format!("{repo}/commits?path=releases/{}&per_page=1", release.replace(' ', "%20")))?;
        let commit = commits.as_ref().and_then(|c| c[0]["sha"].as_str()).context("the release has no commit")?.to_string();
        let files = hub.names(&format!("{repo}/contents?ref={commit}"))?;
        let mut text = |name: &str| -> Result<String> {
            let key = (commit.clone(), name.to_string());
            if let Some(t) = sources.get(&key) {
                return Ok(t.clone());
            }
            let url = format!("https://raw.githubusercontent.com/MiSTer-devel/{repo}/{commit}/{}", name.replace(' ', "%20"));
            let t = patiently(|| {
                let mut r = hub.agent.get(&url).call()?;
                ensure!(r.status().as_u16() == 200, "{url}: {}", r.status());
                Ok(String::from_utf8_lossy(&r.body_mut().read_to_vec()?).into_owned())
            })?;
            sources.insert(key, t.clone());
            Ok(t)
        };
        // The project the release was built from: the one with its name, else the closest.
        let (low, stem) = (rbf.to_lowercase(), |f: &str| f.rsplit_once('.').map_or("", |x| x.0).to_lowercase());
        let mut projects: Vec<&String> = files.iter().filter(|f| f.ends_with(".qsf")).collect();
        projects.sort_by_key(|f| (stem(f) != low, !low.starts_with(&stem(f)), f.len()));
        let macros = match projects.first() {
            Some(f) => confstr::macros(&text(f)?),
            None => Default::default(),
        };
        let mut menus: Vec<(Menu, String)> = Vec::new();
        for f in files.iter().filter(|f| f.ends_with(".sv") || f.ends_with(".v")) {
            if let Some(m) = confstr::read(&text(f)?, &macros) {
                menus.push((m, f.clone()));
            }
        }
        // One repository can hold several machines; the menu names its own.
        menus.sort_by_key(|(m, f)| (!m.core_name.eq_ignore_ascii_case(&rbf), !m.core_name.eq_ignore_ascii_case(&core.folder), stem(f) != low, f.clone()));
        if let Some((m, source)) = menus.into_iter().next() {
            found.push(CoreMenu {
                release,
                commit,
                source,
                rbf,
                core_name: if m.core_name.is_empty() { core.folder.clone() } else { m.core_name },
                slots: m.slots,
                options: m.options,
                unclear: m.unclear,
                official: false,
            });
        }
    }
    let ours = |m: &CoreMenu| m.core_name.eq_ignore_ascii_case(&core.folder);
    found.sort_by_key(|m| {
        (preferred != Some(&m.rbf), !ours(m), !released.contains(&m.release), !m.rbf.eq_ignore_ascii_case(&m.core_name), m.rbf.len(), m.rbf.clone())
    });
    if let Some(m) = found.into_iter().next() {
        return Ok(m);
    }
    let (rbf, release) = unread.context("no releases found")?;
    eprintln!("Note: {}: no menu definition found in its source", core.folder);
    Ok(CoreMenu { rbf, release, core_name: core.folder.clone(), ..CoreMenu::default() })
}

#[cfg(test)]
mod tests {
    use super::{is_official, split_release};
    #[test]
    fn release_names() {
        assert_eq!(split_release("SunSparcStation20_55mhz_20261114.rbf"), Some(("SunSparcStation20_55mhz", "20261114")));
        assert_eq!(split_release("menu.rbf"), None);
        let released = ["MacPPC7300OC_20261220.rbf".to_string()];
        assert!(is_official("MacPPC7300OC", &released) && !is_official("MacPPC7300", &released));
    }
}
