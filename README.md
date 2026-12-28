# DiskFetch for MiSTer

A menu for downloading hard disks, CD-ROMs, tapes and NVRAM files for MiSTer's computer cores. It runs on the MiSTer, from the Scripts menu. Disks are downloaded only when you ask for them, from archive.org.

- Shows which cores have downloads
- Puts files where the core looks, on the SD card or a USB drive
- Checks free space before downloading, and says how long it should take on that drive
- Keeps smaller zips in memory, so a slow SD card only has to write the disk itself
- Downloads over several connections, because archive.org limits the speed of each one
- Shows download and extraction speed, and continues interrupted downloads
- Never replaces a disk you have used, unless you choose **Reset to original**
- **Download secondary copy** saves another copy under a name you choose, with its own NVRAM
- Adds each hard disk to the MiSTer menu, under **DiskFetch**, with settings and NVRAM of its own
- Can also make a disk the one its core starts with
- Makes some disks bigger as it installs them, with the file system on them

## Install

Unzip `DiskFetch_MiSTer.zip` onto the root of the SD card, then run `diskfetch` from the Scripts menu.

Over ssh, `/media/fat/Scripts/diskfetch.sh --help` lists commands that work without the menu.

## Other lists

DiskFetch shows the disks listed in DiskDB, and checks for new ones each time it starts. To add someone else's, name it in `/media/fat/diskfetch.ini`, much like in `downloader.ini`:

```ini
[someones_disks]
db_url = https://example.com/db.json
```

Everything appears in one menu, and added disks say which list they come from. To hide the DiskDB list, add `[diskdb]` with `enabled = false`. Add only lists you trust: DiskFetch checks that files arrive as the list describes, not what is on them.

## Good to know

- MiSTer uses the first folder it finds for a core, and looks at USB drives before the SD card. If you put a core's first disk on a USB drive, the core stops looking on the SD card. DiskFetch says so and copies the core's ROM files across.
- FAT32 drives can't hold files of 4 GB or more. Use exFAT.
- Some cores don't remember floppies, tapes or CDs. Pick those in the core's own menu.

## The database

The disks are listed in a repository of their own, DiskDB: [DiskDB_MiSTer](https://github.com/danifunker/DiskDB_MiSTer), so new ones appear without updating the app. Its README explains how to add one.

## Layout

| Path | What |
|---|---|
| `crates/diskfetch-core` | Download, extraction, storage and install logic |
| `crates/diskfetch-tui` | The menu |
| `crates/diskfetch-build` | Builds `db.json` for a database repository, and reads slots from cores' source |

## Developing

The menu runs on macOS and Linux against a folder standing in for the MiSTer:

```bash
mkdir -p sdcard/media/fat sdcard/media/usb0
cargo run -p diskfetch-tui -- --root sdcard --db ../DiskDB_MiSTer/db.json
```

For the MiSTer itself, with Docker running and [cross](https://github.com/cross-rs/cross) installed:

```bash
cross build --release -p diskfetch-tui --target armv7-unknown-linux-gnueabihf && scripts/package.sh
```

## License

DiskFetch is free software under the GNU General Public License, version 2 or, at your option, any later version. See [LICENSE](LICENSE).
