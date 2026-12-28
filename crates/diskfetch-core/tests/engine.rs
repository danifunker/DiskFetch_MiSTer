mod support;
use diskfetch_core::install::{remove, suggest_name, typed_stem, Plan};
use diskfetch_core::memory::Memory;
use diskfetch_core::progress::Progress;
use diskfetch_core::state::{Install, State};
use diskfetch_core::storage::Storage;
use diskfetch_core::{http, mount, Cancelled};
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
    assert_eq!(suggest_name(w.db.core("Alpha").unwrap(), p, &dir), "disk (2)");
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
    let work = s.target(0, "ALPHA").join(".diskfetch");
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
        let work = s.target(0, "ALPHA").join(".diskfetch");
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
    let plan = Plan::new(w.db.core("Alpha").unwrap(), p, &s, 0, None).unwrap().with_memory(None);
    let sp = plan.space().unwrap();
    assert_eq!(sp.peak, p.download_size() + p.installed_size() + (32 << 20));
    assert_eq!(sp.written, p.download_size() + p.installed_size());
    assert!(sp.fits());
    // In memory, the zip costs the drive neither space nor time.
    let sp = plan.with_memory(Some(Memory { dir: w.path("ram"), limit: 1 << 30 })).space().unwrap();
    assert_eq!((sp.peak, sp.written), (p.installed_size() + (32 << 20), p.installed_size()));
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

#[test]
fn zips_in_memory_install_leave_nothing_and_can_be_continued() {
    let w = world(&["fat"]);
    let s = Storage::detect(&w.root());
    let (core, p) = (w.db.core("Alpha").unwrap(), w.db.package("os").unwrap());
    let ram = |limit| Some(Memory { dir: w.path("ram"), limit });
    let plan = |limit| Plan::new(core, p, &s, 0, None).unwrap().with_memory(ram(limit));
    let part = s.target(0, "ALPHA").join(".diskfetch").join(format!("{}.part", p.downloads[0].sha1));

    // Every try fails after some data: what arrived must end up on the drive.
    w.server.files.lock().unwrap().get_mut("os.zip").unwrap().1 = Mood::Stalls;
    let progress = Progress::default();
    std::thread::scope(|t| {
        let job = t.spawn(|| plan(1 << 30).run(&s, &http::agent(), &progress));
        while progress.snapshot().2 < 10_000 {
            std::thread::yield_now();
        }
        progress.cancel();
        assert!(job.join().unwrap().unwrap_err().is::<Cancelled>());
    });
    let kept = fs::read(&part).unwrap();
    assert!(kept.len() >= 10_000 && w.server.files.lock().unwrap()["os.zip"].0.starts_with(&kept));
    assert!(!w.path("ram").exists());

    // Continuing uses that, then a fresh copy goes through memory.
    w.set_mood(Mood::Good);
    plan(1 << 30).run(&s, &http::agent(), &Progress::default()).unwrap();
    assert!(w.server.log.lock().unwrap().iter().any(|r| r.starts_with(&format!("bytes={}-", kept.len()))));
    let copy = Plan::new(core, p, &s, 0, Some("copy")).unwrap().with_memory(ram(1 << 30));
    copy.run(&s, &http::agent(), &Progress::default()).unwrap();
    let dir = s.target(0, "ALPHA");
    assert!(fs::read(dir.join("copy.img")).unwrap() == w.disk && !w.path("ram").exists() && !dir.join(".diskfetch").exists());

    // Too big for memory: on the drive, as before.
    let sp = Plan::new(core, p, &s, 0, Some("c")).unwrap().with_memory(ram(10)).space().unwrap();
    assert_eq!(sp.written, p.download_size() + p.installed_size());
}

#[test]
fn several_databases_join_and_survive_each_others_trouble() {
    use diskfetch_core::sources::{load, read, Source};
    let w = world(&["fat"]);
    let s = Storage::detect(&w.root());
    let main = serde_json::to_string(&w.db).unwrap();
    // Another list: same id as ours, a core we know in other letters, one it adds, and one with no such slot.
    let mut other = w.db.clone();
    other.packages.truncate(1);
    other.packages[0].cores = vec!["ALPHA".into(), "New".into(), "Empty2".into()];
    other.cores[1].core_name = Some("HIJACKED".into());
    other.cores[2].folder = "New".into();
    other.cores[0].folder = "Empty2".into();
    other.cores[0].slots.clear();
    let mut evil = w.db.clone();
    evil.cores[0].core_name = Some("../../linux".into());
    let put = |n: &str, t: String| w.server.files.lock().unwrap().insert(n.into(), (t.into_bytes(), Mood::Good));
    put("main.json", main.clone());
    put("other.json", serde_json::to_string(&other).unwrap());
    put("evil.json", serde_json::to_string(&evil).unwrap());
    let u = |n: &str| format!("{}/{n}", w.server.url);
    let ini = format!("[bob]\ndb_url = {}\n[evil]\ndb_url = {}\n", u("other.json"), u("evil.json"));
    fs::write(w.path("media/fat/diskfetch.ini"), ini).unwrap();
    let sources = read(&s, &u("main.json")).unwrap();
    let get = |list: &[Source]| load(&s, &http::agent(), list, std::time::Duration::from_secs(5)).unwrap();

    let (db, note) = get(&sources);
    assert_eq!(note.unwrap(), "Couldn't load evil");
    assert_eq!(db.packages.len(), w.db.packages.len() + 1);
    let p = db.package("bob/os").unwrap();
    assert_eq!((p.cores.clone(), p.source.as_deref()), (vec!["Alpha".to_string(), "New".into()], Some("bob")));
    assert_eq!(db.core("Alpha").unwrap().core_name(), "ALPHA", "an added list can't redefine a core");

    // Bob goes offline: his disks stay, as last seen.
    w.server.files.lock().unwrap().remove("other.json");
    let (db, note) = get(&sources);
    assert!(db.package("bob/os").is_some() && note.unwrap().starts_with("Couldn't update bob"));
}

/// A 3 MB Mac disk: a map, a stand-in driver, and an HFS volume with a folder and two files.
fn mac_disk(kind: &str) -> Vec<u8> {
    use disk_core::filesystem::{CreateDirectoryOptions, CreateFileOptions, EditableFilesystem, Filesystem};
    let (sectors, start) = (6144u32, 96u32);
    let parts = [("Apple_Driver43".to_string(), 64, 32), (kind.to_string(), start, sectors - start)];
    let mut d = part_tables::apm::build_minimal_apm(&parts, 512, sectors).build_apm_blocks(None);
    d.resize(sectors as usize * 512, 0);
    d[64 * 512..96 * 512].fill(0xd7);
    let volume = fs_mac::hfs::create_blank_hfs((sectors - start) as u64 * 512, 512, "Test HD").unwrap();
    d[start as usize * 512..][..volume.len()].copy_from_slice(&volume);
    let mut fs = fs_mac::hfs::HfsFilesystem::open(std::io::Cursor::new(&mut d), start as u64 * 512).unwrap();
    let root = fs.root().unwrap();
    let dir = fs.create_directory(&root, "System Folder", &CreateDirectoryOptions::default()).unwrap();
    for (name, seed) in [("System", 5), ("Finder", 6)] {
        let data = noise(200_000, seed);
        fs.create_file(&dir, name, &mut &data[..], data.len() as u64, &CreateFileOptions::default()).unwrap();
    }
    fs.sync_metadata().unwrap();
    drop(fs);
    d
}

#[test]
fn disks_can_be_made_bigger_in_memory_or_on_the_drive() {
    use diskfetch_core::db::Resize;
    use disk_core::filesystem::Filesystem;
    let size = 40 << 20;
    let disk = mac_disk("Apple_HFS");
    let mut w = world(&["fat"]);
    let zip = zip_of(&[("m.img", &disk)]);
    let p = w.db.packages.iter_mut().find(|p| p.id == "mac").unwrap();
    p.resize = Some(Resize { partition: 3, sizes: vec![size] });
    let d = &mut p.downloads[0];
    (d.sha1, d.size, d.zip) = (sha1(&zip), zip.len() as u64, true);
    (d.files[0].member, d.files[0].size) = ("m.img".into(), disk.len() as u64);
    w.server.files.lock().unwrap().insert("disk.img".into(), (zip, Mood::Good));

    let s = Storage::detect(&w.root());
    let (core, p) = (w.db.core("Se30").unwrap(), w.db.package("mac").unwrap());
    let plan = |name| Plan::new(core, p, &s, 0, Some(name)).unwrap();
    assert!(plan("x").with_size(p, Some(50 << 20)).unwrap_err().to_string().contains("comes in 40 MB"));
    let ram = Some(Memory { dir: w.path("ram"), limit: 1 << 30 });
    for (name, memory) in [("ram", ram), ("card", None)] {
        let plan = plan(name).with_size(p, Some(size)).unwrap().with_memory(memory.clone());
        let extra = if memory.is_some() { 0 } else { (p.downloads[0].size + disk.len() as u64) as i64 };
        assert_eq!(plan.space().unwrap().written as i64, size as i64 + 512 + extra);
        let i = plan.run(&s, &http::agent(), &Progress::default()).unwrap();
        assert_eq!(i.size, Some(size));
        let path = s.target(0, "SE30").join(format!("{name}.img"));
        let mut made = fs::read(&path).unwrap();
        assert_eq!(made.len() as u64, size);
        assert!(made[64 * 512..96 * 512].iter().all(|b| *b == 0xd7), "the driver is untouched");
        let map = part_tables::apm::Apm::parse(&mut std::io::Cursor::new(&made)).unwrap();
        assert_eq!((map.ddr.block_count, map.entries[2].block_count), ((size / 512) as u32, (size / 512) as u32 - 96));
        let mut fs2 = fs_mac::hfs::HfsFilesystem::open(std::io::Cursor::new(&mut made), 96 * 512).unwrap();
        assert!(fs2.fsck().unwrap().errors.is_empty());
        let root = fs2.root().unwrap();
        let dir = fs2.list_directory(&root).unwrap().into_iter().find(|e| e.name == "System Folder").unwrap();
        let file = fs2.list_directory(&dir).unwrap().into_iter().find(|e| e.name == "Finder").unwrap();
        assert!(fs2.read_file(&file, 1 << 20).unwrap() == noise(200_000, 6));
        assert!(!s.target(0, "SE30").join(".diskfetch").exists() && !w.path("ram").exists());
        // Resetting keeps the size that was chosen.
        assert_eq!(Plan::reset(core, p, &s, &i).unwrap().space().unwrap().installed, size + 512);
    }
}

#[test]
fn disks_that_cant_grow_say_so_and_change_nothing() {
    let t = tempfile::tempdir().unwrap();
    let (a, b) = (t.path().join("a"), t.path().join("b"));
    for (disk, partition, why) in [
        (mac_disk("Apple_UNIX_SVR2"), 3, "Apple_UNIX_SVR2, which can't"),
        (mac_disk("Apple_HFS"), 2, "Apple_Driver43, which can't"),
        (mac_disk("Apple_HFS"), 9, "no such partition"),
        (noise(100_000, 1), 1, "no Apple partition map"),
    ] {
        fs::write(&a, &disk).unwrap();
        let e = diskfetch_core::resize::grow(&a, &b, partition, 40 << 20).unwrap_err();
        assert!(format!("{e:#}").contains(why), "{e:#}");
        assert!(fs::read(&a).unwrap() == disk);
    }
}

#[test]
fn a_disk_without_nvram_doesnt_get_another_disks() {
    let w = world(&["fat"]);
    let s = Storage::detect(&w.root());
    let core = w.db.core("Alpha").unwrap();
    let with = install(&w, "Alpha", "os", None).unwrap();
    mount::mount(&s, core, &with).unwrap();
    assert!(mount::current(&s, core, "nvram").is_some());
    let mut without = with.clone();
    without.files = vec![diskfetch_core::state::InstalledFile { name: "other.img".into(), slot: "disk0".into() }];
    mount::mount(&s, core, &without).unwrap();
    assert!(mount::current(&s, core, "nvram").is_none());
    // One the user picked stays.
    fs::write(w.path("media/fat/config/ALPHA.s4"), b"games/ALPHA/mine.nvr").unwrap();
    mount::mount(&s, core, &without).unwrap();
    assert_eq!(mount::current(&s, core, "nvram").unwrap(), "games/ALPHA/mine.nvr");
}

fn with_launcher(w: &mut World, rbf: &str) {
    let mgl = format!("<m>\n\t<rbf>_Computer/{rbf}</rbf>\n\t<setname same_dir=\"1\">os-alpha</setname>\n</m>\n");
    w.db.packages[0].mgl.insert("Alpha".into(), mgl);
}

#[test]
fn launchers_follow_their_disks() {
    use diskfetch_core::launch::{add, menu_path, sync};
    let mut w = world(&["usb0", "fat"]);
    with_launcher(&mut w, "Alpha");
    let s = Storage::detect(&w.root());
    let (core, p) = (w.db.core("Alpha").unwrap().clone(), w.db.packages[0].clone());
    let get = |drive, name| Plan::new(&core, &p, &s, drive, name).unwrap().run(&s, &http::agent(), &Progress::default()).unwrap();
    let saved = |f: &str| fs::read(w.path("media/fat/config").join(f)).map(|d| String::from_utf8(d).unwrap().trim_end_matches('\0').to_string());
    let menu = w.path("media/fat/_DiskFetch/_Alpha computer");

    let first = get(1, None);
    let one = add(&s, &core, &p, &first).unwrap().unwrap();
    assert_eq!(menu_path(&one), "DiskFetch > Alpha computer > Title of os");
    assert_eq!(saved("os-alpha.s0").unwrap(), "games/ALPHA/disk.img");
    assert_eq!(saved("os-alpha.s4").unwrap(), "games/ALPHA/disk.nvr");
    assert!(saved("ALPHA.s0").is_err(), "the core's usual setup is left alone");

    // A copy on another drive has a setup of its own.
    let second = get(0, Some("Dev"));
    let two = add(&s, &core, &p, &second).unwrap().unwrap();
    assert_eq!((two.setname.as_str(), menu_path(&two).as_str()), ("os-alpha-2", "DiskFetch > Alpha computer > Title of os - Dev"));
    assert_eq!(saved("os-alpha-2.s0").unwrap(), "../usb0/games/ALPHA/Dev.img");
    assert!(fs::read_to_string(menu.join("Title of os - Dev.mgl")).unwrap().contains(">os-alpha-2<"));

    // The core is renamed, and the user has changed a mount: only the launcher is corrected.
    fs::write(w.path("media/fat/config/os-alpha.s0"), "games/ALPHA/mine.img").unwrap();
    fs::remove_file(menu.join("Title of os - Dev.mgl")).unwrap();
    with_launcher(&mut w, "Alpha_66MHz");
    assert!(sync(&s, &w.db).is_empty());
    for f in ["Title of os.mgl", "Title of os - Dev.mgl"] {
        assert!(fs::read_to_string(w.path("media/fat/_DiskFetch/_Alpha computer").join(f)).unwrap().contains("Alpha_66MHz"));
    }
    assert_eq!(fs::read_to_string(w.path("media/fat/config/os-alpha.s0")).unwrap(), "games/ALPHA/mine.img");

    // A reset keeps it; removing takes it and its settings, and nothing else.
    let state = State::load(&s).unwrap();
    Plan::reset(&core, &p, &s, &state.installs[0]).unwrap().run(&s, &http::agent(), &Progress::default()).unwrap();
    let find = |t: &str| State::load(&s).unwrap().installs.into_iter().find(|i| i.title() == t).unwrap();
    assert_eq!(find("disk.img").launcher.unwrap().setname, "os-alpha");
    fs::write(w.path("media/fat/config/os-alpha.CFG"), "x").unwrap();
    fs::write(w.path("media/fat/config/os-alphabet.CFG"), "x").unwrap();
    remove(&s, &core, &find("disk.img")).unwrap();
    let mut left: Vec<_> = fs::read_dir(w.path("media/fat/config")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    left.sort();
    assert_eq!(left, ["os-alpha-2.s0", "os-alpha-2.s4", "os-alphabet.CFG"]);
    remove(&s, &core, &find("Dev.img")).unwrap();
    assert!(!w.path("media/fat/_DiskFetch").exists());
}

#[test]
fn a_disk_takes_an_extension_its_core_lists() {
    let mut w = world(&["fat"]);
    let core = w.db.cores.iter_mut().find(|c| c.folder == "Alpha").unwrap();
    core.slots.get_mut("disk0").unwrap().ext = vec!["vhd".into(), "im*".into()];
    let keep = w.db.core("Alpha").unwrap().slots["disk0"].clone();
    assert_eq!((keep.fit("a.img"), keep.fit("a.hda"), keep.fit("a.iso")), (Some("a.img".into()), Some("a.img".into()), None));
    w.db.cores.iter_mut().find(|c| c.folder == "Alpha").unwrap().slots.get_mut("disk0").unwrap().ext = vec!["vhd".into()];
    let i = install(&w, "Alpha", "os", None).unwrap();
    assert_eq!(i.title(), "disk.vhd");
    assert_eq!(install(&w, "Alpha", "os", Some("copy")).unwrap().title(), "copy.vhd");
}
