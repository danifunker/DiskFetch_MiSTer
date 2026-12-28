//! DiskFetch: a menu for downloading disk images on a MiSTer.
mod app;
#[cfg(test)]
mod tests;
mod ui;

use anyhow::{bail, Context, Result};
use app::App;
use diskfetch_core::db::Db;
use diskfetch_core::install::Plan;
use diskfetch_core::progress::{human, Progress, RateMeter};
use diskfetch_core::storage::Storage;
use diskfetch_core::{http, mount, sources};
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DB_URL: &str = "https://raw.githubusercontent.com/danifunker/DiskDB_MiSTer/main/db.json";

const HELP: &str = "DiskFetch - disk images for MiSTer cores

  diskfetch                      open the menu
  diskfetch list [CORE]          list cores with downloads, or one core's packages
  diskfetch install PACKAGE      download without the menu
      --core CORE             needed when a package suits several cores
      --drive N               drive number from `diskfetch drives` (default: where the core looks now)
      --name NAME             save under another name
      --size SIZE             make the disk bigger, for example 500M, if it can be
      --mount                 load it the next time the core starts
  diskfetch drives               list drives and free space

  --root DIR                  use DIR in place of / (for testing)
  --db FILE                   use a local database file

Add other people's lists in /media/fat/diskfetch.ini:
  [a_name]
  db_url = https://address/of/db.json";

fn main() -> Result<()> {
    let mut words = Vec::new();
    let mut opts = std::collections::HashMap::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("diskfetch {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--mount" => {
                opts.insert(a, String::new());
            }
            "--root" | "--db" | "--core" | "--drive" | "--name" | "--size" => {
                let v = args.next().with_context(|| format!("{a} needs a value"))?;
                opts.insert(a, v);
            }
            _ if a.starts_with('-') => bail!("Unknown option {a}\n\n{HELP}"),
            _ => words.push(a),
        }
    }
    let root = PathBuf::from(opts.get("--root").map(String::as_str).unwrap_or("/"));
    let storage = Storage::detect(&root);
    if !storage.fat().is_dir() {
        bail!("{} not found. Run this on a MiSTer, or use --root for testing.", storage.fat().display());
    }
    let agent = http::agent();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    if words == ["drives"] {
        for (i, d) in storage.drives.iter().enumerate() {
            println!("{i}  {:<16} {:>9} free  {}", d.label, human(diskfetch_core::storage::free_space(&d.path)?), d.path.display());
        }
        return Ok(());
    }
    if words.is_empty() {
        println!("Checking for new disks...");
    }
    let (db, note) = load_db(&storage, &agent, opts.get("--db").map(Path::new))?;
    match words.as_slice() {
        [] => run_menu(App::new(db, storage, agent, note)?),
        ["list"] => {
            for c in &db.cores {
                let n = db.packages_for(&c.folder).count();
                if n > 0 {
                    println!("{:<20} {n:>3}  {}", c.folder, c.name);
                }
            }
            Ok(())
        }
        ["list", core] => {
            let core = db.core(core).with_context(|| format!("No core called {core}"))?;
            for p in db.packages_for(&core.folder) {
                println!("{:<24} {:>9} -> {:>9}  {}", p.id, human(p.download_size()), human(p.installed_size()), p.title);
            }
            Ok(())
        }
        ["install", id] => install(&db, &storage, &agent, id, &opts),
        _ => bail!("{HELP}"),
    }
}

fn load_db(storage: &Storage, agent: &http::Agent, file: Option<&Path>) -> Result<(Db, Option<String>)> {
    if let Some(f) = file {
        let text = std::fs::read_to_string(f).with_context(|| f.display().to_string())?;
        return Ok((Db::parse(&text)?, None));
    }
    let sources = sources::read(storage, DB_URL)?;
    // Don't make someone without a network wait for every timeout.
    sources::load(storage, agent, &sources, Duration::from_secs(8))
}

fn install(
    db: &Db, storage: &Storage, agent: &http::Agent, id: &str, opts: &std::collections::HashMap<String, String>,
) -> Result<()> {
    let package = db.package(id).with_context(|| format!("No package called {id}"))?;
    let folder = match opts.get("--core") {
        Some(c) => c,
        None if package.cores.len() == 1 => &package.cores[0],
        None => bail!("Choose one with --core: {}", package.cores.join(", ")),
    };
    let core = db.core(folder).with_context(|| format!("No core called {folder}"))?;
    if !package.cores.contains(&core.folder) {
        bail!("{} doesn't suit {}", package.title, core.name);
    }
    let drive = match opts.get("--drive") {
        Some(n) => n.parse().ok().filter(|n| *n < storage.drives.len()).context("No such drive")?,
        None => storage.home(core.core_name()).map_or(storage.drives.len() - 1, |h| h.drive),
    };
    let hidden = storage.hidden_by_move(core.core_name(), drive);
    if !hidden.is_empty() {
        println!("Copying {} ROM files, because {} will now look on that drive", hidden.len(), core.name);
        diskfetch_core::install::copy_hidden(&hidden, &storage.target(drive, core.core_name()))?;
    }
    let name = opts.get("--name").map(|n| diskfetch_core::install::typed_stem(package, n));
    let size = opts.get("--size").map(|s| diskfetch_core::resize::parse(s)).transpose()?;
    let plan = Plan::new(core, package, storage, drive, name.as_deref())?.with_size(package, size)?;
    let space = plan.space()?;
    if let Some(rate) = diskfetch_core::speed::expected(storage, &plan.dir) {
        println!("Takes {}, if the download keeps up", diskfetch_core::speed::about(space.written, rate));
    }
    let progress = Arc::new(Progress::default());
    let done = std::thread::scope(|s| {
        let job = s.spawn(|| plan.run(storage, agent, &progress));
        let mut meter = RateMeter::default();
        while !job.is_finished() {
            std::thread::sleep(Duration::from_millis(500));
            let (phase, label, at, total) = progress.snapshot();
            meter.update(Instant::now(), phase, &label, at);
            let rate = meter.rate().map(|r| format!("{}/s", human(r as u64))).unwrap_or_default();
            println!("{phase:?} {label}: {} of {} {rate}", human(at), human(total));
        }
        job.join().expect("install thread")
    })?;
    println!("Installed {} in {}", done.title(), done.dir.display());
    if let Some(l) = diskfetch_core::launch::add(storage, core, package, &done)? {
        println!("In the MiSTer menu: {}", diskfetch_core::launch::menu_path(&l));
    }
    if opts.contains_key("--mount") {
        let m = mount::mount(storage, core, &done)?;
        m.mounted.iter().for_each(|x| println!("Will load: {x}"));
        m.manual.iter().for_each(|x| println!("Pick this in the core's menu: {x}"));
    }
    Ok(())
}

fn run_menu(mut app: App) -> Result<()> {
    let mut term = ratatui::init();
    let result = (|| -> Result<()> {
        while !app.quit {
            app.tick();
            term.draw(|f| ui::draw(f, &app))?;
            if event::poll(Duration::from_millis(200))? {
                if let Event::Key(k) = event::read()? {
                    if k.kind != KeyEventKind::Release {
                        app.key(k.code);
                    }
                }
            }
        }
        Ok(())
    })();
    ratatui::restore();
    result
}
