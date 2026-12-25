//! The databases to show, from `/media/fat/diskdb.ini`.
//!
//! The file is optional and looks like Downloader's:
//!
//! ```ini
//! [someones_disks]
//! db_url = https://example.com/db.json
//! ```
//!
//! DiskDB's own list is always there too, unless `[diskdb]` says `enabled = false`.
use crate::db::Db;
use crate::state::write_atomic;
use crate::storage::Storage;
use crate::{http, names};
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Section name of DiskDB's own list. Its packages keep their plain ids.
pub const MAIN: &str = "diskdb";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub id: String,
    pub url: String,
}

pub fn read(storage: &Storage, main_url: &str) -> Result<Vec<Source>> {
    let path = storage.fat().join("diskdb.ini");
    match std::fs::read_to_string(&path) {
        Ok(t) => parse(&t, main_url).with_context(|| format!("There's a mistake in {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => parse("", main_url),
        Err(e) => Err(e).with_context(|| format!("Can't read {}", path.display())),
    }
}

fn parse(text: &str, main_url: &str) -> Result<Vec<Source>> {
    let mut list = vec![(Source { id: MAIN.into(), url: main_url.into() }, true)];
    let mut current: Option<usize> = None;
    for (n, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        let at = format!("line {}", n + 1);
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        if let Some(id) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let id = id.trim();
            // The name becomes part of a filename and of package ids.
            names::validate(id).with_context(|| at.clone())?;
            let found = list.iter().position(|(s, _)| s.id.eq_ignore_ascii_case(id));
            if found.is_some_and(|i| i > 0) {
                bail!("{at}: [{id}] is there twice");
            }
            current = Some(found.unwrap_or_else(|| {
                list.push((Source { id: id.into(), url: String::new() }, true));
                list.len() - 1
            }));
            continue;
        }
        let (key, value) = line.split_once('=').with_context(|| format!("{at}: expected `name = value`"))?;
        let section = &mut list[current.with_context(|| format!("{at}: a [section] has to come first"))?];
        let value = value.trim().trim_matches(['"', '\'']);
        match key.trim().to_lowercase().as_str() {
            "db_url" if value.starts_with("https://") || value.starts_with("http://") => section.0.url = value.into(),
            "db_url" => bail!("{at}: db_url has to be a web address"),
            "enabled" => section.1 = !matches!(value.to_lowercase().as_str(), "false" | "no" | "0" | "off"),
            other => bail!("{at}: unknown setting {other}"),
        }
    }
    if let Some((s, _)) = list.iter().find(|(s, on)| *on && s.url.is_empty()) {
        bail!("[{}] has no db_url", s.id);
    }
    Ok(list.into_iter().filter(|(_, on)| *on).map(|(s, _)| s).collect())
}

fn cache(storage: &Storage, id: &str) -> PathBuf {
    storage.config_dir().join("databases").join(format!("{id}.json"))
}

/// Fetches every list at once and joins them. One that can't be reached is shown as last seen;
/// one that is broken is left out. Either way the note says which.
pub fn load(storage: &Storage, agent: &http::Agent, sources: &[Source], built_in: &str, patience: Duration) -> Result<(Db, Option<String>)> {
    let (tx, rx) = mpsc::channel();
    for (i, s) in sources.iter().enumerate() {
        let (tx, agent, url) = (tx.clone(), agent.clone(), s.url.clone());
        std::thread::spawn(move || tx.send((i, http::get_text(&agent, &url))));
    }
    drop(tx);
    let deadline = Instant::now() + patience;
    let mut fetched: Vec<Option<Db>> = sources.iter().map(|_| None).collect();
    while let Ok((i, text)) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        // Only a list that makes sense replaces the last good one.
        if let Some((db, text)) = text.ok().and_then(|t| Some((Db::parse(&t).ok()?, t))) {
            let _ = write_atomic(&cache(storage, &sources[i].id), text.as_bytes());
            fetched[i] = Some(db);
        }
    }

    let (mut old, mut missing) = (vec![], vec![]);
    let mut all = Db { v: crate::db::FORMAT, ..Db::default() };
    for (s, db) in sources.iter().zip(fetched) {
        let db = db.or_else(|| {
            let last = std::fs::read_to_string(cache(storage, &s.id)).ok().and_then(|t| Db::parse(&t).ok());
            let last = last.or_else(|| (s.id == MAIN).then(|| Db::parse(built_in).ok()).flatten());
            if last.is_some() { old.push(s.id.as_str()) } else { missing.push(s.id.as_str()) }
            last
        });
        if let Some(db) = db {
            all.join(db, (s.id != MAIN).then_some(s.id.as_str()));
        }
    }
    let mut notes = vec![];
    if !old.is_empty() {
        notes.push(match sources.len() {
            1 => "Couldn't check for new disks; showing the last known list".into(),
            _ => format!("Couldn't update {}; showing the last known list", old.join(", ")),
        });
    }
    if !missing.is_empty() {
        notes.push(format!("Couldn't load {}", missing.join(", ")));
    }
    Ok((all, (!notes.is_empty()).then(|| notes.join(". "))))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ids(t: &str) -> Result<Vec<String>, String> {
        parse(t, "https://main").map(|v| v.into_iter().map(|s| format!("{}={}", s.id, s.url)).collect()).map_err(|e| format!("{e:#}"))
    }
    #[test]
    fn settings() {
        assert_eq!(ids("").unwrap(), ["diskdb=https://main"]);
        assert_eq!(ids("; hi\n[bob]\r\ndb_url = 'https://b/db.json'\n").unwrap(), ["diskdb=https://main", "bob=https://b/db.json"]);
        assert_eq!(ids("[diskdb]\ndb_url=https://fork\n").unwrap(), ["diskdb=https://fork"]);
        assert_eq!(ids("[DiskDB]\nenabled = false\n[b]\ndb_url=https://b").unwrap(), ["b=https://b"]);
        for (bad, why) in [
            ("[b]\n", "no db_url"),
            ("db_url = https://x", "section"),
            ("[../x]\ndb_url = https://x", "line 1"),
            ("[b]\ndb_url = file:///x", "web address"),
            ("[b]\ncolour = red", "unknown setting"),
            ("[b]\ndb_url=https://b\n[B]\n", "twice"),
        ] {
            assert!(ids(bad).unwrap_err().contains(why), "{bad:?}: {:?}", ids(bad));
        }
    }
}
