//! A small web server that can misbehave, and a fake SD card.
#![allow(dead_code)]
use diskfetch_core::db::*;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq)]
pub enum Mood {
    Good,
    /// Closes the connection part-way through each of the first few answers.
    Drops,
    IgnoresRanges,
    /// Turns away the first few requests, as a busy archive.org does.
    Busy,
    /// Sends half of what was asked, slowly drops the line, and does so every time.
    Stalls,
}

type Files = Arc<Mutex<HashMap<String, (Vec<u8>, Mood)>>>;

pub struct Server {
    pub url: String,
    pub files: Files,
    /// Range header of each request.
    pub log: Arc<Mutex<Vec<String>>>,
}

pub fn serve() -> Server {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    let files: Files = Default::default();
    let log: Arc<Mutex<Vec<String>>> = Default::default();
    let (f, g) = (files.clone(), log.clone());
    std::thread::spawn(move || {
        let drops = Arc::new(AtomicUsize::new(0));
        for s in l.incoming().flatten() {
            let (f, g, drops) = (f.clone(), g.clone(), drops.clone());
            std::thread::spawn(move || {
            let mut r = BufReader::new(s);
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            let path = line.split(' ').nth(1).unwrap_or("/")[1..].to_string();
            let mut range = String::new();
            loop {
                line.clear();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if line.to_lowercase().starts_with("range:") {
                    range = line[6..].trim().to_string();
                }
            }
            g.lock().unwrap().push(range.clone());
            let mut s = r.into_inner();
            let Some((data, mood)) = f.lock().unwrap().get(&path).cloned() else {
                let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            };
            if mood == Mood::Busy && drops.fetch_add(1, SeqCst) < 4 {
                let _ = s.write_all(b"HTTP/1.1 503 Slow Down\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                return;
            }
            let span = range.strip_prefix("bytes=").and_then(|x| x.split_once('-'));
            let (head, body) = match span {
                Some((a, b)) if mood != Mood::IgnoresRanges => {
                    let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
                    (format!("206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}", data.len()), &data[a..=b])
                }
                _ => ("200 OK".to_string(), &data[..]),
            };
            let _ = write!(s, "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let mut send = body.len();
            if mood == Mood::Drops && drops.fetch_add(1, SeqCst) < 2 {
                send /= 2;
            }
            if mood == Mood::Stalls {
                send /= 2;
            }
            let _ = s.write_all(&body[..send]);
            });
        }
    });
    Server { url, files, log }
}

pub fn sha1(d: &[u8]) -> String {
    diskfetch_core::http::hex(&Sha1::digest(d))
}

/// Data that doesn't compress to nothing, so partial downloads are meaningful.
pub fn noise(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

pub fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (n, d) in files {
        z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(d).unwrap();
    }
    z.finish().unwrap().into_inner()
}

pub struct World {
    pub dir: tempfile::TempDir,
    pub server: Server,
    pub db: Db,
    pub disk: Vec<u8>,
    pub nvram: Vec<u8>,
}

impl World {
    pub fn root(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }
    pub fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }
    pub fn set_mood(&self, m: Mood) {
        self.server.files.lock().unwrap().values_mut().for_each(|f| f.1 = m);
    }
}

/// One Alpha-like core (NVRAM in the package) and one SE/30-like core (default NVRAM).
pub fn world(drives: &[&str]) -> World {
    let dir = tempfile::tempdir().unwrap();
    for d in drives {
        std::fs::create_dir_all(dir.path().join("media").join(d)).unwrap();
    }
    let server = serve();
    let (disk, nvram) = (noise(300_000, 7), noise(512, 9));
    let zip = zip_of(&[("inner/disk.img", &disk), ("README.txt", b"hi"), ("AS200.nvr", &nvram)]);
    let slot = |index, kind, ext: &str, remembered| Slot { index, kind, ext: vec![ext.into()], remembered };
    let slots = BTreeMap::from([
        ("disk0".to_string(), slot(0, Kind::Hdd, "img", true)),
        ("tape0".to_string(), slot(1, Kind::Tape, "qic", false)),
        ("nvram".to_string(), slot(4, Kind::Nvram, "nvr", true)),
    ]);
    let file = |member: &str, name: &str, d: &[u8], slot: &str| DbFile {
        member: member.into(),
        name: name.into(),
        size: d.len() as u64,
        slot: slot.into(),
    };
    let get = |name: &str, d: &[u8], zip: bool, files: Vec<DbFile>| Download {
        urls: vec![format!("{}/{name}", server.url)],
        size: d.len() as u64,
        sha1: sha1(d),
        zip,
        files,
    };
    let core = |folder: &str, default_nvram| Core {
        folder: folder.into(),
        name: format!("{folder} computer"),
        repo: String::new(),
        core_name: Some(folder.to_uppercase()),
        slots: slots.clone(),
        default_nvram,
    };
    let pkg = |id: &str, cores: &[&str], downloads| Package {
        id: id.into(),
        title: format!("Title of {id}"),
        description: "A test disk.".into(),
        notes: None,
        cores: cores.iter().map(|c| c.to_string()).collect(),
        source: None,
        resize: None,
        mgl: BTreeMap::new(),
        downloads,
    };
    let db = Db {
        v: FORMAT,
        cores: vec![
            core("Empty", None),
            core("Alpha", None),
            core("Se30", Some(get("ref.nvr", &nvram, false, vec![file("", "ref.nvr", &nvram, "nvram")]))),
        ],
        packages: vec![
            pkg("os", &["Alpha"], vec![get("os.zip", &zip, true, vec![file("inner/disk.img", "disk.img", &disk, "disk0"), file("AS200.nvr", "disk.nvr", &nvram, "nvram")])]),
            pkg("mac", &["Se30"], vec![get("disk.img", &disk, false, vec![file("", "mac.img", &disk, "disk0")])]),
            pkg("tape", &["Alpha"], vec![get("disk.img", &disk, false, vec![file("", "t.qic", &disk, "tape0")])]),
        ],
    };
    let db = Db::parse(&serde_json::to_string(&db).unwrap()).unwrap();
    server.files.lock().unwrap().extend([
        ("os.zip".to_string(), (zip, Mood::Good)),
        ("disk.img".to_string(), (disk.clone(), Mood::Good)),
        ("ref.nvr".to_string(), (nvram.clone(), Mood::Good)),
    ]);
    World { dir, server, db, disk, nvram }
}
