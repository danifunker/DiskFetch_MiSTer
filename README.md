# DiskDB for MiSTer

A menu for downloading hard disks, CD-ROMs, tapes and NVRAM files for MiSTer's computer cores. It runs on the MiSTer, from the Scripts menu. Disks are downloaded only when you ask for them, from archive.org.

- Shows which cores have downloads
- Puts files where the core looks, on the SD card or a USB drive
- Checks free space before downloading, and says how long it should take on that drive
- Keeps smaller zips in memory, so a slow SD card only has to write the disk itself
- Downloads over several connections, because archive.org limits the speed of each one
- Shows download and extraction speed, and continues interrupted downloads
- Never replaces a disk you have used, unless you choose **Reset to original**
- **Download secondary copy** saves another copy under a name you choose, with its own NVRAM
- Can load a disk and its NVRAM the next time the core starts

## Install

Unzip `DiskDB_MiSTer.zip` onto the root of the SD card, then run `diskdb` from the Scripts menu.

Over ssh, `/media/fat/Scripts/diskdb.sh --help` lists commands that work without the menu.

## Other lists

DiskDB has its own list of disks, which it updates each time it starts. To add someone else's, name it in `/media/fat/diskdb.ini`, much like in `downloader.ini`:

```ini
[someones_disks]
db_url = https://example.com/db.json
```

Everything appears in one menu, and added disks say which list they come from. To hide DiskDB's own list, add `[diskdb]` with `enabled = false`. Add only lists you trust: DiskDB checks that files arrive as the list describes, not what is on them.

## Good to know

- MiSTer uses the first folder it finds for a core, and looks at USB drives before the SD card. If you put a core's first disk on a USB drive, the core stops looking on the SD card. DiskDB says so and copies the core's ROM files across.
- FAT32 drives can't hold files of 4 GB or more. Use exFAT.
- Some cores don't remember floppies, tapes or CDs. Pick those in the core's own menu.

## Adding a download

1. Upload the file to archive.org, as a zip or as it is.
2. Add a file to `data/packages/<core folder>/`:

   ```yaml
   id: alpha-nt4-tse
   title: "Windows NT 4.0 Terminal Server (Alpha)"
   description: "Windows NT 4.0 Terminal Server for Alpha with its NVRAM file."
   cores: [DecAlphaStation200]
   item: mister-decalpha                # archive.org item
   files:
     - path: "Windows/NT4TSE_2GB.zip"   # a zip: list what to take out of it
       extract:
         - member: "NT4TSE_2GB.img"
           slot: disk0
     - path: "Windows/nt4tse.nvr"       # not a zip: give its slot
       slot: nvram
       as: "NT4TSE_2GB.nvr"             # optional: save under another name
   ```

   When several cores can use the same disk, name a group from `data/groups.yaml` in place of `cores`, for example `groups: [mac-68k]`. You can use both, for a group plus one more core. Put the file in a folder named after the group.

   List the main disk first. `notes:` shows a highlighted line in the menu, and `mirrors:` under a file lists full addresses of identical copies.
3. Run `cargo run -p diskdb-build -- db` and commit `db/db.json` with your file. Sizes and checksums are filled in for you, and mistakes such as a wrong slot or an extension the core can't open are reported.

If the core has no file in `data/overlays/` yet, add one with the slots from its `CONF_STR`. `remembered: true` is for slots that start with `SC`.

## Layout

| Path | What |
|---|---|
| `data/cores.json` | Computer cores from the MiSTer wiki; refresh with `diskdb-build cores` |
| `data/overlays/` | Each core's slots and default NVRAM |
| `data/groups.yaml` | Cores that can use the same disks |
| `data/packages/` | One file per download |
| `db/db.json` | Built from the above; what the MiSTer reads |
| `crates/diskdb-core` | Download, extraction, storage and install logic |
| `crates/diskdb-tui` | The menu |
| `crates/diskdb-build` | The database builder |

## Developing

The menu runs on macOS and Linux against a folder standing in for the MiSTer:

```bash
mkdir -p sdcard/media/fat sdcard/media/usb0
cargo run -p diskdb-tui -- --root sdcard --db db/db.json
```

For the MiSTer itself, with Docker running and [cross](https://github.com/cross-rs/cross) installed:

```bash
cross build --release -p diskdb-tui --target armv7-unknown-linux-gnueabihf && scripts/package.sh
```
