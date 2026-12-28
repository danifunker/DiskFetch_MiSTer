//! Drives the menu with key presses against a fake SD card and web server.
#[path = "../../diskfetch-core/tests/support/mod.rs"]
mod support;
use crate::app::App;
use crate::ui;
use diskfetch_core::storage::Storage;
use diskfetch_core::{http, mount};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyCode::{self, *};
use ratatui::Terminal;
use std::fs;
use std::time::Duration;
use support::*;

fn app(w: &World) -> App {
    App::new(w.db.clone(), Storage::detect(&w.root()), http::agent(), None).unwrap()
}

fn screen_at(a: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| ui::draw(f, a)).unwrap();
    t.backend().to_string()
}

fn screen(a: &App) -> String {
    screen_at(a, 80, 25)
}

fn press(a: &mut App, keys: &[KeyCode]) {
    for k in keys {
        a.key(*k);
        // Every screen must also fit a low-resolution console.
        screen_at(a, 40, 15);
    }
}

fn sees(a: &App, what: &str) {
    let s = screen(a);
    assert!(s.contains(what), "expected {what:?} in:\n{s}");
}

fn finish(a: &mut App) {
    for _ in 0..600 {
        a.tick();
        if a.job.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("download didn't finish");
}

#[test]
fn download_mount_copy_reset_remove() {
    let w = world(&["fat"]);
    let mut a = app(&w);
    sees(&a, "Alpha computer");
    sees(&a, "2 available");
    assert!(!screen(&a).contains("Empty computer"));
    press(&mut a, &[Tab]);
    sees(&a, "Empty computer");
    press(&mut a, &[Tab, Enter]);
    sees(&a, "Title of os");
    press(&mut a, &[Enter]);
    sees(&a, "Hard disk + NVRAM");
    press(&mut a, &[Enter]);
    sees(&a, "Needs free:");
    sees(&a, "Takes:      under a minute");
    press(&mut a, &[Enter]);
    finish(&mut a);
    sees(&a, "Load it the next time the core starts?");
    press(&mut a, &[Enter]);
    sees(&a, "Hard disk: disk.img");
    press(&mut a, &[Enter]);
    sees(&a, "loads at start");
    sees(&a, "Download secondary copy");
    let s = Storage::detect(&w.root());
    assert_eq!(mount::current(&s, w.db.core("Alpha").unwrap(), "disk0").unwrap(), "games/ALPHA/disk.img");

    // Secondary copy, renamed by typing.
    press(&mut a, &[Down, Enter]);
    sees(&a, "disk (2)_");
    press(&mut a, &[Backspace; 8]);
    press(&mut a, &[Char('d'), Char('i'), Char('s'), Char('k'), Enter]);
    sees(&a, "already exists");
    press(&mut a, &[Char('X'), Enter]);
    sees(&a, "diskX.img");
    press(&mut a, &[Enter]);
    finish(&mut a);
    press(&mut a, &[Down, Enter]);
    let dir = w.path("media/fat/games/ALPHA");
    assert!(dir.join("disk.img").exists() && dir.join("diskX.img").exists() && dir.join("diskX.nvr").exists());

    // Reset defaults to No.
    fs::write(dir.join("disk.img"), b"my work").unwrap();
    press(&mut a, &[Enter, Down, Enter]);
    sees(&a, "will be lost");
    press(&mut a, &[Enter]);
    assert!(a.job.is_none());
    assert_eq!(fs::read(dir.join("disk.img")).unwrap(), b"my work");
    press(&mut a, &[Enter, Up, Enter]);
    finish(&mut a);
    assert_eq!(fs::read(dir.join("disk.img")).unwrap(), w.disk);

    press(&mut a, &[Esc]);
    sees(&a, "diskX.img");
    // Resetting moved disk.img to the end of the list, so diskX.img is first.
    press(&mut a, &[Enter, Up, Enter]);
    sees(&a, "Remove this copy?");
    press(&mut a, &[Up, Enter]);
    assert!(!dir.join("diskX.img").exists() && dir.join("disk.img").exists());
}

#[test]
fn moving_to_usb_warns_and_brings_roms_along() {
    let w = world(&["usb0", "fat"]);
    fs::create_dir_all(w.path("media/fat/games/ALPHA")).unwrap();
    fs::write(w.path("media/fat/games/ALPHA/boot0.rom"), b"rom").unwrap();
    let mut a = app(&w);
    press(&mut a, &[Enter, Enter, Enter]);
    sees(&a, "SD card  (used now)");
    press(&mut a, &[Up, Enter]);
    assert!(!screen(&a).contains("Where should it go?"));
    sees(&a, "will use this drive from now on");
    sees(&a, "1 ROM file(s)");
    press(&mut a, &[Enter]);
    finish(&mut a);
    assert_eq!(fs::read(w.path("media/usb0/games/ALPHA/boot0.rom")).unwrap(), b"rom");
    assert!(w.path("media/usb0/games/ALPHA/disk.img").exists());
}

#[test]
fn a_users_own_file_is_never_replaced() {
    let w = world(&["fat"]);
    fs::create_dir_all(w.path("media/fat/games/ALPHA")).unwrap();
    fs::write(w.path("media/fat/games/ALPHA/disk.img"), b"mine").unwrap();
    let mut a = app(&w);
    press(&mut a, &[Enter, Enter, Enter]);
    sees(&a, "It won't be replaced");
    press(&mut a, &[Enter, Enter]);
    finish(&mut a);
    assert_eq!(fs::read(w.path("media/fat/games/ALPHA/disk.img")).unwrap(), b"mine");
    assert!(w.path("media/fat/games/ALPHA/disk (2).img").exists());
}

#[test]
fn the_name_can_be_entered_with_arrows_only() {
    let w = world(&["fat"]);
    fs::create_dir_all(w.path("media/fat/games/ALPHA")).unwrap();
    fs::write(w.path("media/fat/games/ALPHA/disk.img"), b"mine").unwrap();
    let mut a = app(&w);
    press(&mut a, &[Enter, Enter, Enter]);
    // From Done: Delete, then up into the letters.
    press(&mut a, &[Left, Enter, Left, Left, Enter]);
    press(&mut a, &[Up, Enter]);
    sees(&a, "disk (2U_");
}

#[test]
fn a_dead_server_gives_a_message_not_a_crash() {
    let w = world(&["fat"]);
    w.server.files.lock().unwrap().get_mut("os.zip").unwrap().0[50] ^= 1;
    let mut a = app(&w);
    press(&mut a, &[Enter, Enter, Enter, Enter]);
    finish(&mut a);
    sees(&a, "checksum mismatch");
    press(&mut a, &[Enter]);
    sees(&a, "[ Download ]");
}

#[test]
fn an_installed_disk_says_where_it_is_in_the_mister_menu() {
    let mut w = world(&["fat"]);
    w.db.packages[0].mgl.insert("Alpha".into(), "<m><setname same_dir=\"1\">os</setname></m>".into());
    let mut a = app(&w);
    press(&mut a, &[Enter, Enter, Enter, Enter]);
    finish(&mut a);
    sees(&a, "Start it from the MiSTer menu:");
    sees(&a, "DiskFetch > Alpha computer > Title of os");
    press(&mut a, &[Enter]);
    sees(&a, "disk.img");
    assert!(w.path("media/fat/_DiskFetch/_Alpha computer/Title of os.mgl").exists());
}
