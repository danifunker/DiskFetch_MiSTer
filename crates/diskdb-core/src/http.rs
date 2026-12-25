//! Resumable downloads.
use crate::progress::{Phase, Progress};
use anyhow::{bail, Context, Result};
use sha1::{Digest, Sha1};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;
pub use ureq::Agent;
use ureq::ResponseExt;

/// Asking for a piece at a time bounds how long a dead connection can hang,
/// because the client's body timeout covers a whole response.
const CHUNK: u64 = 32 << 20;
const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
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

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("DiskDB_MiSTer/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(40)))
        .timeout_recv_body(Some(CHUNK_TIMEOUT))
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

    let mut buf = vec![0u8; 256 << 10];
    let mut failures = 0;
    // archive.org redirects to a storage node; go straight there after the first piece.
    let mut direct: Option<String> = None;
    while at < size {
        progress.check()?;
        let end = (at + CHUNK).min(size) - 1;
        let before = at;
        let target = direct.clone().unwrap_or_else(|| url.to_string());
        let result = (|| -> Result<()> {
            let resp = agent.get(&target).header("Range", format!("bytes={at}-{end}")).call()?;
            let status = resp.status().as_u16();
            match status {
                206 => {
                    let range = resp.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or("");
                    if !range.starts_with(&format!("bytes {at}-")) || !range.ends_with(&format!("/{size}")) {
                        return Err(Permanent(format!("The file on the server has changed ({range})")).into());
                    }
                }
                200 => {
                    // This server ignores ranges: start over and take the lot.
                    file.set_len(0)?;
                    hasher = Sha1::new();
                    at = 0;
                    progress.start(Phase::Downloading, label, 0, size);
                }
                // A storage node we were sent to may just have moved; the original address decides.
                400..=499 if direct.is_none() && !matches!(status, 408 | 416 | 429) => {
                    return Err(Permanent(format!("{label} isn't available (server answered {status})")).into());
                }
                _ => bail!("Server answered {status}"),
            }
            direct = Some(resp.get_uri().to_string());
            let mut body = resp.into_body().into_reader();
            loop {
                progress.check()?;
                let n = body.read(&mut buf)?;
                if n == 0 {
                    return Ok(());
                }
                if at + n as u64 > size {
                    bail!("The server sent more data than expected");
                }
                file.write_all(&buf[..n]).context("Can't write to the drive")?;
                hasher.update(&buf[..n]);
                at += n as u64;
                progress.add(n as u64);
            }
        })();
        if at > before {
            failures = 0;
        } else {
            failures += 1;
        }
        if let Err(e) = result {
            if e.is::<crate::Cancelled>() || e.is::<Permanent>() {
                return Err(e);
            }
            // A full or unplugged drive won't fix itself.
            if e.chain().any(|c| c.to_string() == "Can't write to the drive") {
                return Err(e);
            }
            direct = None;
            if failures >= MAX_FAILURES {
                return Err(e.context(format!("Couldn't download {label}")));
            }
            for _ in 0..(1u32 << failures.min(4)) * 4 {
                progress.check()?;
                std::thread::sleep(Duration::from_millis(250));
            }
        } else if failures >= MAX_FAILURES {
            bail!("Couldn't download {label}: the server sent nothing");
        }
    }
    file.sync_all()?;
    Ok(hex(&hasher.finalize()))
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
