mod support;
use diskdb_core::install::{remove, suggest_name, typed_stem, Plan};
use diskdb_core::progress::Progress;
use diskdb_core::state::{Install, State};
use diskdb_core::storage::Storage;
use diskdb_core::{http, mount, Cancelled};
use std::fs;
use support::*;

fn install(w: &World, core: &str, id: &str, name: Option<&str>) -> anyhow::Result<Install> {
    let s = Storage::detect(&w.root());
    let drive = s.drives.len() - 1;
    Plan::new(w.db.core(core).unwrap(), w.db.package(id).unwrap(), &s, drive, name)?.run(&s, &http::agent(), &Progress::default())
}

#[test]
fn installs_and_leaves_nothing_behind() {
    let w = world(&["fat"]);
    let i = install(&w, "Alpha", "os", None).unwrap();
    let dir = w.path("media/fat/games/ALPHA");
    assert_eq!(fs::read(dir.join("disk.img")).unwrap(), w.disk);
    assert_eq!(fs::read(dir.join("disk.nvr")).unwrap(), w.nvram);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "no temp files or README");
    assert_eq!(State::load(&Storage::detect(&w.root())).unwrap().installs, [i]);
}

#[test]
fn never_overwrites_and_copies_are_independent() {
    let w = world(&["fat"]);
    let first = install(&w, "Alpha", "os", None).unwrap();
    let dir = w.path("media/fat/games/ALPHA");
    fs::write(dir.join("disk.img"), b"my work").unwrap();
    assert!(install(&w, "Alpha", "os", None).unwrap_err().to_string().contains("already exists"));
    assert!(install(&w, "Alpha", "os", Some("DISK")).is_err(), "names differ only by case");

    let p = w.db.package("os").unwrap();
    assert_eq!(suggest_name(p, &dir), "disk (2)");
    assert_eq!(typed_stem(p, "Dev box.IMG"), "Dev box");
    assert_eq!(typed_stem(p, "v7.5"), "v7.5");
    let second = install(&w, "Alpha", "os", Some("Dev box")).unwrap();
    assert_eq!(fs::read(dir.join("Dev box.img")).unwrap(), w.disk);
    assert_eq!(fs::read(dir.join("Dev box.nvr")).unwrap(), w.nvram, "the copy has its own NVRAM");
    assert_eq!(fs::read(dir.join("disk.img")).unwrap(), b"my work");

    // Reset one, remove the other.
    let s = Storage::detect(&w.root());
    let core = w.db.core("Alpha").unwrap();
    Plan::reset(core, p, &s, &first).unwrap().run(&s, &http::agent(), &Progress::default()).unwrap();
    assert_eq!(fs::read(dir.join("disk.img")).unwrap(), w.disk);
    assert_eq!(State::load(&s).unwrap().installs.len(), 2);
    remove(&s, core, &second).unwrap();
    assert!(dir.join("disk.img").exists() && !dir.join("Dev box.img").exists() && !dir.join("Dev box.nvr").exists());
    assert_eq!(State::load(&s).unwrap().installs, [first]);
}

#[test]
fn failed_reset_keeps_the_users_disk() {
    let w = world(&["fat"]);
    let i = install(&w, "Alpha", "os", None).unwrap();
    let disk = w.path("media/fat/games/ALPHA/disk.img");
    fs::write(&disk, b"my work").unwrap();
    w.server.files.lock().unwrap().get_mut("os.zip").unwrap().0[1000] ^= 0xff;
    let s = Storage::detect(&w.root());
    let plan = Plan::reset(w.db.core("Alpha").unwrap(), w.db.package("os").unwrap(), &s, &i).unwrap();
    let e = plan.run(&s, &http::agent(), &Progress::default()).unwrap_err();
    assert!(e.to_string().contains("checksum"), "{e:#}");
    assert_eq!(fs::read(&disk).unwrap(), b"my work");
}

#[test]
fn survives_dropped_connections() {
    let w = world(&["fat"]);
    w.set_mood(Mood::Drops);
    install(&w, "Alpha", "os", None).unwrap();
    let log = w.server.log.lock().unwrap();
    assert!(log.len() >= 3 && !log[1].starts_with("bytes=0-"), "resumed: {log:?}");
}

/// A 21 MB file: eleven pieces, more than there are connections.
fn big(w: &World) -> (Vec<u8>, std::path::PathBuf) {
    let data = noise(21_000_001, 3);
    w.server.files.lock().unwrap().insert("big".into(), (data.clone(), Mood::Good));
    (data, w.path("big.part"))
}

fn fetch(w: &World, data: &[u8], part: &std::path::Path, p: &Progress) -> anyhow::Result<()> {
    http::download(&http::agent(), &[format!("{}/big", w.server.url)], data.len() as u64, &sha1(data), part, "big", p)
}

#[test]
fn big_files_arrive_in_order_over_several_connections() {
    for mood in [Mood::Good, Mood::Drops, Mood::Busy, Mood::IgnoresRanges] {
        let w = world(&["fat"]);
        let (data, part) = big(&w);
        w.set_mood(mood);
        let p = Progress::default();
        fetch(&w, &data, &part, &p).unwrap();
        assert!(fs::read(&part).unwrap() == data);
        assert_eq!(p.snapshot().2, data.len() as u64, "progress counts each byte once");
    }
}

#[test]
fn stopping_a_big_file_leaves_a_usable_start() {
    let w = world(&["fat"]);
    let (data, part) = big(&w);
    let p = Progress::default();
    let r = std::thread::scope(|s| {
        let job = s.spawn(|| fetch(&w, &data, &part, &p));
        while p.snapshot().2 < 5_000_000 && !job.is_finished() {
            std::thread::yield_now();
        }
        p.cancel();
        job.join().unwrap()
    });
    let kept = fs::read(&part).unwrap();
    assert!(data.starts_with(&kept));
    if let Err(e) = r {
        assert!(e.is::<Cancelled>(), "{e:#}");
    }
    fetch(&w, &data, &part, &Progress::default()).unwrap();
    assert!(fs::read(&part).unwrap() == data);
}

#[test]
fn copes_with_servers_that_ignore_ranges() {
    let w = world(&["fat"]);
    w.set_mood(Mood::IgnoresRanges);
    // A leftover partial file must not end up glued to the full answer.
    let s = Storage::detect(&w.root());
    let d = &w.db.package("os").unwrap().downloads[0];
    let work = s.target(0, "ALPHA").join(".diskdb");
    fs::create_dir_all(&work).unwrap();
    let start = w.server.files.lock().unwrap()["os.zip"].0[..5000].to_vec();
    fs::write(work.join(format!("{}.part", d.sha1)), start).unwrap();
    install(&w, "Alpha", "os", None).unwrap();
    assert_eq!(fs::read(w.path("media/fat/games/ALPHA/disk.img")).unwrap(), w.disk);
}

#[test]
fn continues_partial_downloads_and_recovers_from_bad_ones() {
    for good in [true, false] {
        let w = world(&["fat"]);
        let s = Storage::detect(&w.root());
        let p = w.db.package("os").unwrap();
        let work = s.target(0, "ALPHA").join(".diskdb");
        fs::create_dir_all(&work).unwrap();
        let start = if good { w.server.files.lock().unwrap()["os.zip"].0[..5000].to_vec() } else { vec![0; 5000] };
        fs::write(work.join(format!("{}.part", p.downloads[0].sha1)), start).unwrap();
        let plan = Plan::new(w.db.core("Alpha").unwrap(), p, &s, 0, None).unwrap();
        assert_eq!(plan.space().unwrap().download, p.download_size() - 5000);
        plan.run(&s, &http::agent(), &Progress::default()).unwrap();
        assert!(w.server.log.lock().unwrap()[0].starts_with("bytes=5000-"));
        assert_eq!(fs::read(w.path("media/fat/games/ALPHA/disk.img")).unwrap(), w.disk);
    }
}

#[test]
fn uses_the_next_address_when_one_is_down() {
    let mut w = world(&["fat"]);
    let d = &mut w.db.packages[0].downloads[0];
    d.urls.insert(0, format!("{}/gone.zip", w.server.url));
    let t = std::time::Instant::now();
    install(&w, "Alpha", "os", None).unwrap();
    assert!(t.elapsed().as_secs() < 2, "a missing file isn't retried");
}

#[test]
fn cancelling_keeps_the_partial_download_only() {
    let w = world(&["fat"]);
    let s = Storage::detect(&w.root());
    let plan = Plan::new(w.db.core("Alpha").unwrap(), w.db.package("os").unwrap(), &s, 0, None).unwrap();
    let progress = Progress::default();
    progress.cancel();
    assert!(plan.run(&s, &http::agent(), &progress).unwrap_err().is::<Cancelled>());
    assert!(State::load(&s).unwrap().installs.is_empty());
    assert!(!w.path("media/fat/games/ALPHA/disk.img").exists());
}

#[test]
fn space_counts_zip_and_contents_together() {
    let w = world(&["fat"]);
    let s = Storage::detect(&w.root());
    let p = w.db.package("os").unwrap();
    let sp = Plan::new(w.db.core("Alpha").unwrap(), p, &s, 0, None).unwrap().space().unwrap();
    assert_eq!(sp.peak, p.download_size() + p.installed_size() + (32 << 20));
    assert!(sp.fits());
}

#[test]
fn gives_a_disk_without_nvram_the_cores_default_and_mounts_both() {
    let w = world(&["usb0", "fat"]);
    let s = Storage::detect(&w.root());
    let core = w.db.core("Se30").unwrap();
    let i = Plan::new(core, w.db.package("mac").unwrap(), &s, 0, None).unwrap().run(&s, &http::agent(), &Progress::default()).unwrap();
    assert_eq!(fs::read(w.path("media/usb0/games/SE30/mac.nvr")).unwrap(), w.nvram);
    mount::mount(&s, core, &i).unwrap();
    let rec = fs::read(w.path("media/fat/config/SE30.s0")).unwrap();
    assert_eq!(rec.len(), 1024);
    assert_eq!(mount::current(&s, core, "disk0").unwrap(), "../usb0/games/SE30/mac.img");
    assert_eq!(mount::current(&s, core, "nvram").unwrap(), "../usb0/games/SE30/mac.nvr");
    remove(&s, core, &i).unwrap();
    assert!(mount::current(&s, core, "disk0").is_none(), "removing a disk clears its saved mount");
}

#[test]
fn tapes_are_left_for_the_cores_menu_and_usb_boot_is_refused() {
    let w = world(&["fat"]);
    let s = Storage::detect(&w.root());
    let i = install(&w, "Alpha", "tape", None).unwrap();
    let m = mount::mount(&s, w.db.core("Alpha").unwrap(), &i).unwrap();
    assert_eq!((m.mounted.len(), m.manual.len()), (0, 1));
    fs::create_dir_all(w.path("media/fat/config")).unwrap();
    fs::write(w.path("media/fat/config/device.bin"), 1u32.to_le_bytes()).unwrap();
    assert!(mount::mount(&s, w.db.core("Alpha").unwrap(), &i).is_err());
}
