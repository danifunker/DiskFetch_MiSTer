//! Resumable downloads.
use crate::progress::{Phase, Progress};
use anyhow::{bail, Context, Result};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::Duration;
pub use ureq::Agent;
use ureq::ResponseExt;

/// archive.org limits the speed of each connection, not of each visitor, so one file is fetched
/// over several. Six is also the most Update All uses at once.
const CONNECTIONS: usize = 6;
/// Small enough that little is lost when stopping, big enough for the card: MiSTer writes
/// to it synchronously, so small writes are several times slower.
const CHUNK: u64 = 2 << 20;
/// Pieces fetched ahead of the one being written, which bounds memory use.
const WINDOW: u64 = 2 * CONNECTIONS as u64 * CHUNK;
/// How long one piece may take. What did arrive is kept, so a slow line still gets there.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
/// Servers without ranges send the whole file in one go.
const WHOLE_TIMEOUT: Duration = Duration::from_secs(6 * 3600);
/// Failures in a row without a single new byte before giving up.
const MAX_FAILURES: u32 = 5;

/// Trying again won't help: the file is gone or isn't the one we want.
#[derive(Debug)]
struct Permanent(String);
impl std::fmt::Display for Permanent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Permanent {}

/// The server answered a request for a piece with the whole file.
#[derive(Debug)]
struct NoRanges;
impl std::fmt::Display for NoRanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The server can't send part of a file")
    }
}
impl std::error::Error for NoRanges {}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("DiskFetch_MiSTer/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(40)))
        .timeout_recv_body(Some(CHUNK_TIMEOUT))
        .max_idle_connections(CONNECTIONS)
        .max_idle_connections_per_host(CONNECTIONS)
        .http_status_as_error(false)
        .build()
        .into()
}

pub fn get_text(agent: &ureq::Agent, url: &str) -> Result<String> {
    let mut r = agent.get(url).call().with_context(|| format!("Can't reach {url}"))?;
    if r.status().as_u16() != 200 {
        bail!("{url}: server answered {}", r.status());
    }
    Ok(r.body_mut().with_config().limit(64 << 20).read_to_string()?)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Downloads to `part`, continuing whatever is already there, and checks the SHA-1.
pub fn download(
    agent: &ureq::Agent, urls: &[String], size: u64, sha1: &str, part: &Path, label: &str, progress: &Progress,
) -> Result<()> {
    let mut last = None;
    for url in urls {
        // A resumed file that turns out corrupt is worth one clean retry.
        for _ in 0..2 {
            let resumed = part.metadata().map(|m| m.len() > 0).unwrap_or(false);
            match attempt(agent, url, size, part, label, progress) {
                Ok(hash) if hash.eq_ignore_ascii_case(sha1) => return Ok(()),
                Ok(_) => {
                    std::fs::remove_file(part)?;
                    last = Some(anyhow::anyhow!("{label} arrived damaged (checksum mismatch)"));
                    if !resumed {
                        break;
                    }
                }
                Err(e) if e.is::<crate::Cancelled>() => return Err(e),
                Err(e) => {
                    last = Some(e);
                    break;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("{label} has no download address")))
}

fn attempt(agent: &ureq::Agent, url: &str, size: u64, part: &Path, label: &str, progress: &Progress) -> Result<String> {
    let mut hasher = Sha1::new();
    let mut at = part.metadata().map(|m| m.len()).unwrap_or(0);
    if at > size {
        std::fs::remove_file(part)?;
        at = 0;
    }
    if at > 0 {
        progress.start(Phase::Verifying, label, 0, at);
        hash_file(part, &mut hasher, progress)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(part)
        .with_context(|| format!("Can't write {}", part.display()))?;
    progress.start(Phase::Downloading, label, at, size);
    match fetch_pieces(agent, url, size, at, &mut file, &mut hasher, label, progress) {
        Err(e) if e.is::<NoRanges>() => {
            hasher = Sha1::new();
            fetch_whole(agent, url, size, &mut file, &mut hasher, label, progress)?;
        }
        r => r?,
    }
    file.sync_all()?;
    Ok(hex(&hasher.finalize()))
}

struct Pieces {
    /// Start of the next piece nobody has taken.
    next: u64,
    /// Everything before this is in the file.
    written: u64,
    /// Fetched but waiting for an earlier piece.
    ready: BTreeMap<u64, Vec<u8>>,
    /// Workers allowed to run; lowered when the server says it's busy.
    allowed: usize,
    failed: Option<anyhow::Error>,
}

/// Fetches pieces over several connections and writes them in order. In order matters:
/// the file's length then says exactly what to resume from, and exFAT would otherwise
/// fill the gaps with zeros first, writing everything twice.
#[allow(clippy::too_many_arguments)]
fn fetch_pieces(
    agent: &ureq::Agent, url: &str, size: u64, at: u64, file: &mut File, hasher: &mut Sha1, label: &str, progress: &Progress,
) -> Result<()> {
    let state = Mutex::new(Pieces { next: at, written: at, ready: BTreeMap::new(), allowed: CONNECTIONS, failed: None });
    let changed = Condvar::new();
    // archive.org redirects to a storage node; later pieces go straight there.
    let direct = Mutex::new(None);
    std::thread::scope(|s| {
        for id in 0..CONNECTIONS.min((size - at).div_ceil(CHUNK) as usize) {
            let (state, changed, direct) = (&state, &changed, &direct);
            s.spawn(move || loop {
                let start = {
                    let mut st = state.lock().unwrap();
                    while st.failed.is_none() && id < st.allowed && st.next < size && st.next >= st.written + WINDOW {
                        st = changed.wait(st).unwrap();
                    }
                    if st.failed.is_some() || id >= st.allowed || st.next >= size {
                        return;
                    }
                    let start = st.next;
                    st.next = (start + CHUNK).min(size);
                    start
                };
                let len = CHUNK.min(size - start) as usize;
                let mut data = Vec::with_capacity(len);
                let busy = || {
                    let mut st = state.lock().unwrap();
                    st.allowed = (st.allowed / 2).max(1);
                };
                let stopped = || state.lock().unwrap().failed.is_some();
                let result = fetch_piece(agent, url, direct, size, start, len, &mut data, label, progress, &busy, &stopped);
                let mut st = state.lock().unwrap();
                // Even an unfinished piece is worth keeping if it turns out to be next in line.
                st.ready.insert(start, data);
                if let Err(e) = result {
                    st.failed.get_or_insert(e);
                }
                changed.notify_all();
            });
        }
        let mut st = state.lock().unwrap();
        while st.written < size {
            let here = st.written;
            let Some(data) = st.ready.remove(&here).filter(|d| !d.is_empty()) else {
                if st.failed.is_some() {
                    break;
                }
                st = changed.wait(st).unwrap();
                continue;
            };
            drop(st);
            let wrote = file.write_all(&data).context(DRIVE_ERROR);
            hasher.update(&data);
            st = state.lock().unwrap();
            if let Err(e) = wrote {
                st.failed = Some(e);
                changed.notify_all();
                break;
            }
            st.written += data.len() as u64;
            changed.notify_all();
        }
    });
    match state.into_inner().unwrap().failed {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

const DRIVE_ERROR: &str = "Can't write to the drive";

#[allow(clippy::too_many_arguments)]
fn fetch_piece(
    agent: &ureq::Agent, url: &str, direct: &Mutex<Option<String>>, size: u64, start: u64, len: usize, data: &mut Vec<u8>,
    label: &str, progress: &Progress, busy: &dyn Fn(), stopped: &dyn Fn() -> bool,
) -> Result<()> {
    let end = start + len as u64 - 1;
    let mut failures = 0;
    let mut buf = vec![0u8; 64 << 10];
    while data.len() < len {
        progress.check()?;
        if stopped() {
            return Ok(());
        }
        let before = data.len();
        let shortcut = direct.lock().unwrap().clone();
        let result = (|| -> Result<()> {
            let from = start + data.len() as u64;
            let resp = agent.get(shortcut.as_deref().unwrap_or(url)).header("Range", format!("bytes={from}-{end}")).call()?;
            match resp.status().as_u16() {
                206 => {
                    let range = resp.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or("");
                    if !range.starts_with(&format!("bytes {from}-")) || !range.ends_with(&format!("/{size}")) {
                        return Err(Permanent(format!("The file on the server has changed ({range})")).into());
                    }
                }
                200 => return Err(NoRanges.into()),
                // A storage node we were sent to may just have moved; the original address decides.
                s @ 400..=499 if shortcut.is_none() && !matches!(s, 408 | 416 | 429) => {
                    return Err(Permanent(format!("{label} isn't available (server answered {s})")).into());
                }
                s => {
                    if matches!(s, 429 | 503) {
                        busy();
                    }
                    bail!("Server answered {s}");
                }
            }
            *direct.lock().unwrap() = Some(resp.get_uri().to_string());
            let mut body = resp.into_body().into_reader();
            while data.len() < len {
                progress.check()?;
                let room = buf.len().min(len - data.len());
                match body.read(&mut buf[..room])? {
                    0 => bail!("The connection closed early"),
                    n => {
                        data.extend_from_slice(&buf[..n]);
                        progress.add(n as u64);
                    }
                }
            }
            // Reading to the end lets the connection be used again.
            let _ = body.read(&mut buf[..1]);
            Ok(())
        })();
        let Err(e) = result else { continue };
        if e.is::<crate::Cancelled>() || e.is::<Permanent>() || e.is::<NoRanges>() {
            return Err(e);
        }
        failures = if data.len() > before { 0 } else { failures + 1 };
        *direct.lock().unwrap() = None;
        if failures >= MAX_FAILURES {
            return Err(e.context(format!("Couldn't download {label}")));
        }
        wait(failures, progress)?;
    }
    Ok(())
}

/// One second, then longer after each failure in a row.
fn wait(failures: u32, progress: &Progress) -> Result<()> {
    for _ in 0..(1u32 << failures.min(4)) * 4 {
        progress.check()?;
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

fn fetch_whole(
    agent: &ureq::Agent, url: &str, size: u64, file: &mut File, hasher: &mut Sha1, label: &str, progress: &Progress,
) -> Result<()> {
    let mut buf = vec![0u8; CHUNK as usize];
    let mut failures = 0;
    loop {
        file.set_len(0)?;
        *hasher = Sha1::new();
        progress.start(Phase::Downloading, label, 0, size);
        let result = (|| -> Result<()> {
            let resp = agent.get(url).config().timeout_recv_body(Some(WHOLE_TIMEOUT)).build().call()?;
            if resp.status().as_u16() != 200 {
                bail!("Server answered {}", resp.status());
            }
            let mut body = resp.into_body().into_reader();
            let mut at = 0u64;
            loop {
                let mut n = 0;
                while n < buf.len() {
                    progress.check()?;
                    match body.read(&mut buf[n..])? {
                        0 => break,
                        k => {
                            n += k;
                            progress.add(k as u64);
                        }
                    }
                }
                at += n as u64;
                if at > size {
                    bail!("The server sent more data than expected");
                }
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n]).context(DRIVE_ERROR)?;
                hasher.update(&buf[..n]);
            }
            if at < size {
                bail!("The connection closed early");
            }
            Ok(())
        })();
        let Err(e) = result else { return Ok(()) };
        failures += 1;
        // A full or unplugged drive won't fix itself.
        let hopeless = e.is::<crate::Cancelled>() || e.chain().any(|c| c.to_string() == DRIVE_ERROR);
        if hopeless || failures >= MAX_FAILURES {
            return Err(e);
        }
        wait(failures, progress)?;
    }
}

fn hash_file(path: &Path, hasher: &mut Sha1, progress: &Progress) -> Result<()> {
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 256 << 10];
    loop {
        progress.check()?;
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        hasher.update(&buf[..n]);
        progress.add(n as u64);
    }
}
