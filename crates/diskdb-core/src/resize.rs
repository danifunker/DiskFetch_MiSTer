//! Making a disk bigger as it is installed, with the file system on it.
//!
//! The database says which disks can grow, which partition does, and to which sizes, because
//! "the last partition" is swap on some systems and a file system nobody can grow on others.
//! So far: classic HFS on an Apple partition map.
use anyhow::{bail, ensure, Context, Result};
use fs_mac::hfs::{fit_hfs_volume_to_partition, pick_block_size, HfsFilesystem, HFS_MAX_VOLUME_BYTES};
use fs_mac::hfs_clone::clone_hfs_at;
use part_tables::apm::Apm;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

const SECTOR: u64 = 512;

/// Writes a copy of the disk `src` to `dst`, `size` bytes long, with `partition` (counted from 1
/// in the partition map) grown to fill it. `src` isn't changed, and the copy is checked.
///
/// Space nobody uses is never written, so on a file system with sparse files, such as memory,
/// `dst` takes little more than what is on the disk.
pub fn grow(src: &Path, dst: &Path, partition: u32, size: u64) -> Result<()> {
    let mut disk = File::open(src)?;
    let old = disk.metadata()?.len();
    ensure!(size > old && size.is_multiple_of(SECTOR), "The new size has to be bigger than the disk");
    let map = Apm::parse(&mut disk).context("This disk has no Apple partition map, so it can't be made bigger yet")?;
    ensure!(map.ddr_present && map.ddr.block_size as u64 == SECTOR, "This disk's block size isn't supported");
    let index = (partition as usize).checked_sub(1).filter(|i| *i < map.entries.len()).context("The disk has no such partition")?;
    let entry = &map.entries[index];
    ensure!(entry.partition_type == "Apple_HFS", "Partition {partition} is {}, which can't be made bigger", entry.partition_type);
    ensure!(map.entries.iter().all(|e| e.start_block <= entry.start_block), "Partition {partition} isn't the last on the disk");
    let start = entry.start_block as u64 * SECTOR;
    let len = size - start;
    ensure!(len <= HFS_MAX_VOLUME_BYTES, "That's more than a Mac disk of this kind can be");
    let blocks = u32::try_from(size / SECTOR)?;

    let mut out = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(dst)?;
    // Everything before the partition as it is: the map, and the drivers a Mac boots with.
    disk.seek(SeekFrom::Start(0))?;
    std::io::copy(&mut (&mut disk).take(start), &mut out)?;
    out.set_len(size)?;

    // HFS counts blocks in 16 bits, so a much bigger volume needs bigger blocks: copy the files
    // into a new one instead of stretching the old.
    let mut from = HfsFilesystem::open(&mut disk, start).context("Can't read the Mac volume")?;
    let before = from.volume_summary();
    let (_, report) = clone_hfs_at(&mut from, &mut out, start, len, pick_block_size(len), &before.volume_name)
        .context("Can't copy the Mac volume")?;
    if let Some((path, why)) = report.errors.first().or(report.skipped.first()) {
        bail!("{path} couldn't be copied: {why}");
    }
    fit_hfs_volume_to_partition(&mut out, start, len, &mut |_| {})?;

    // Three numbers in the map; everything else in it stays as the formatter wrote it.
    let entry_at = (1 + index as u64) * SECTOR;
    for (at, value) in [(4, blocks), (entry_at + 12, (len / SECTOR) as u32), (entry_at + 84, (len / SECTOR) as u32)] {
        out.seek(SeekFrom::Start(at))?;
        out.write_all(&value.to_be_bytes())?;
    }
    out.flush()?;

    let mut made = HfsFilesystem::open(&mut out, start).context("Can't read the bigger volume")?;
    let after = made.volume_summary();
    ensure!(
        (after.file_count, after.folder_count) == (before.file_count, before.folder_count),
        "The bigger disk doesn't have every file"
    );
    let check = made.fsck().context("Can't check the bigger volume")?;
    if let Some(e) = check.errors.first() {
        bail!("The bigger disk didn't pass its check: {}", e.message);
    }
    Ok(())
}

/// `100 MB`, `2 GB`: disk sizes as people name them, in steps of 1024.
pub fn label(bytes: u64) -> String {
    const G: u64 = 1 << 30;
    if bytes >= G && bytes.is_multiple_of(G) {
        format!("{} GB", bytes / G)
    } else {
        format!("{} MB", (bytes + (1 << 19)) >> 20)
    }
}

/// `500M` or `2G` into bytes.
pub fn parse(text: &str) -> Result<u64> {
    let t = text.trim().to_uppercase();
    let t = t.strip_suffix('B').unwrap_or(&t);
    let (n, unit) = match (t.strip_suffix('M'), t.strip_suffix('G')) {
        (Some(n), _) => (n, 1u64 << 20),
        (_, Some(n)) => (n, 1 << 30),
        _ => bail!("{text}: write sizes like 500M or 2G"),
    };
    n.trim().parse::<u64>().ok().and_then(|n| n.checked_mul(unit)).with_context(|| format!("{text} isn't a size"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sizes() {
        assert_eq!((label(100 << 20), label(2 << 30), label(21_020_672)), ("100 MB".into(), "2 GB".into(), "20 MB".into()));
        assert_eq!((parse("500M").unwrap(), parse("2 gb").unwrap()), (500 << 20, 2 << 30));
        assert!(parse("12").is_err() && parse("xM").is_err());
    }
}
