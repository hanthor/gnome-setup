/* SPDX-License-Identifier: GPL-3.0-or-later */

//! Tells whether an installation fits next to the data on a disk.
//!
//! The `fit` from systemd-sysinstall is not enough for that. systemd-repart reuses partitions
//! whose type matches a definition, so a disk that is filled by an earlier installation is
//! reported as having enough free space, though nothing would be installed on it.

use std::ffi::OsStr;
use std::fs;
use std::path::Path;

/// The unit of the sizes in sysfs, whatever the sector size of the disk is.
const SECTOR_SIZE: u64 = 512;

/// The first MiB of a disk is reserved for the partition table.
const FIRST_USABLE_SECTOR: u64 = 1024 * 1024 / SECTOR_SIZE;

/// The partition type of an EFI system partition, which definitions can also name "esp".
const ESP_TYPE_UUID: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

/// The size systemd-repart gives a partition at least, if its definition has no `SizeMinBytes=`.
const DEFAULT_MIN_SIZE: u64 = 10 * 1024 * 1024;

/// The least free space an installation next to existing partitions needs.
///
/// Only the partitions from `definitions` that have to be created for sure count, which are
/// those with `CopyBlocks=`, as nothing is copied into an existing partition. Without it an
/// existing partition of the same type can be used, and an existing ESP is used in any case.
/// Whether there is room for those is left to systemd-repart.
///
/// This is a lower bound, e.g. it doesn't know the size of partitions with `CopyBlocks=auto`.
/// `block` is the directory with the block devices in sysfs.
pub fn install_size(definitions: &Path, block: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(definitions) else {
        return 0;
    };

    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension() == Some(OsStr::new("conf")))
        .filter_map(|path| fs::read_to_string(path).ok())
        .filter_map(|definition| new_partition_size(&definition, block))
        .fold(0, u64::saturating_add)
}

/// The size of the largest unpartitioned region of the disk `node`, if it can be determined.
///
/// `block` is the directory with the block devices in sysfs.
pub fn largest_free_region(node: &str, block: &Path) -> Option<u64> {
    let disk = block.join(Path::new(node).file_name()?);
    let disk_end = read_number(&disk.join("size"))?;

    let mut partitions = Vec::new();
    for entry in fs::read_dir(&disk).ok()? {
        let dir = entry.ok()?.path();
        if dir.join("partition").exists() {
            let start = read_number(&dir.join("start"))?;
            partitions.push((start, start + read_number(&dir.join("size"))?));
        }
    }
    partitions.sort_unstable();

    let mut largest = 0;
    let mut used_until = FIRST_USABLE_SECTOR;
    for (start, end) in partitions {
        largest = largest.max(start.saturating_sub(used_until));
        used_until = used_until.max(end);
    }
    largest = largest.max(disk_end.saturating_sub(used_until));

    Some(largest * SECTOR_SIZE)
}

fn read_number(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The least size of the partition described by a systemd-repart definition, if it has to be
/// created in the free space.
fn new_partition_size(definition: &str, block: &Path) -> Option<u64> {
    let value = |key| {
        definition
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(k, _)| k.trim() == key)
            .map(|(_, value)| value.trim())
            .next_back()
    };

    let source = value("CopyBlocks").filter(|source| !source.is_empty())?;
    let is_esp = value("Type").is_some_and(|kind| {
        kind.eq_ignore_ascii_case("esp") || kind.eq_ignore_ascii_case(ESP_TYPE_UUID)
    });
    // systemd-repart drops partitions with a positive priority if they don't fit
    let is_optional = value("Priority")
        .and_then(|priority| priority.parse::<i32>().ok())
        .is_some_and(|priority| priority > 0);
    if is_esp || is_optional {
        return None;
    }

    let min_size = value("SizeMinBytes").and_then(parse_size).unwrap_or(DEFAULT_MIN_SIZE);
    let copy_size = source_size(Path::new(source), block);

    Some(min_size.max(copy_size.unwrap_or(0)))
}

/// The size of the file or block device that `CopyBlocks=` names.
fn source_size(source: &Path, block: &Path) -> Option<u64> {
    // Not a path, e.g. "auto"
    if !source.is_absolute() {
        return None;
    }

    // Block devices are often named by a symlink, e.g. in /dev/disk
    let source = source.canonicalize().unwrap_or(source.to_path_buf());
    if source.starts_with("/dev") {
        return Some(read_number(&block.join(source.file_name()?).join("size"))? * SECTOR_SIZE);
    }

    fs::metadata(source)
        .ok()
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
}

/// Parses a size like "500M", where the suffixes are to the base of 1024.
fn parse_size(size: &str) -> Option<u64> {
    let size = size.strip_suffix('B').unwrap_or(size);
    let digits = size.trim_end_matches(|c: char| !c.is_ascii_digit());
    let exponent = match size[digits.len()..].trim() {
        "" => 0,
        "K" => 1,
        "M" => 2,
        "G" => 3,
        "T" => 4,
        _ => return None,
    };

    digits.parse::<u64>().ok()?.checked_mul(1024u64.pow(exponent))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            // The tests run in parallel, so don't share directories with those of other modules
            let dir = std::env::temp_dir().join(format!(
                "gnome-setup-{}-free-space-{name}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, content: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }

        /// Adds a disk like in /sys/class/block, with (start, size) of each partition in sectors
        fn disk(&self, name: &str, sectors: u64, partitions: &[(u64, u64)]) {
            self.write(&format!("{name}/size"), &format!("{sectors}\n"));
            // Not a partition, but every disk has such directories
            self.write(&format!("{name}/queue/rotational"), "0\n");
            for (i, (start, size)) in partitions.iter().enumerate() {
                let partition = format!("{name}/{name}p{}", i + 1);
                self.write(&format!("{partition}/partition"), &format!("{}\n", i + 1));
                self.write(&format!("{partition}/start"), &format!("{start}\n"));
                self.write(&format!("{partition}/size"), &format!("{size}\n"));
            }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn full_disk_has_next_to_no_free_region() {
        let dir = TestDir::new("full");
        // Everything is used up to the last 7 sectors (3.5 KiB)
        dir.disk("vda", 100_000, &[(2048, 10_000), (12_048, 87_945)]);
        let free = largest_free_region("vda", &dir.0).unwrap();
        assert_eq!(free, 7 * 512);
    }

    #[test]
    fn largest_free_region_is_not_the_sum_of_the_gaps() {
        let dir = TestDir::new("gaps");
        // Listed out of order, with gaps of 1000, 5000 and 3000 sectors
        dir.disk("vda", 30_000, &[(20_000, 7_000), (3_048, 11_952)]);
        assert_eq!(largest_free_region("vda", &dir.0), Some(5_000 * 512));
    }

    #[test]
    fn free_region_of_an_unknown_disk_is_unknown() {
        let dir = TestDir::new("unknown");
        assert_eq!(largest_free_region("vda", &dir.0), None);
    }

    #[test]
    fn install_size_sums_up_the_copied_partitions() {
        let dir = TestDir::new("sum");
        dir.write(
            "20-usr.conf",
            "# SizeMinBytes=9G\n[Partition]\nSizeMinBytes=4G\nCopyBlocks=auto\n",
        );
        // systemd-repart makes partitions at least 10M large by default
        dir.write("21-boot.conf", "[Partition]\nCopyBlocks=auto\n");
        dir.write("README", "[Partition]\nSizeMinBytes=1T\nCopyBlocks=auto\n");
        assert_eq!(install_size(&dir.0, &dir.0), 4 * GIB + 10 * MIB);
    }

    #[test]
    fn install_size_leaves_out_partitions_that_can_be_reused_or_dropped() {
        let dir = TestDir::new("reused");
        dir.write(
            "20-usr.conf",
            "[Partition]\nSizeMinBytes=4G\nCopyBlocks=auto\n",
        );
        // An existing ESP is used, even if the definition has something to copy into a new one
        dir.write(
            "10-esp.conf",
            "[Partition]\n  Type=esp\n  SizeMinBytes=500M\n  CopyBlocks=auto",
        );
        dir.write(
            "11-esp.conf",
            "[Partition]\nType=C12A7328-F81F-11D2-BA4B-00A0C93EC93B\nSizeMinBytes=500M\nCopyBlocks=auto\n",
        );
        // An existing partition of the same type is kept as it is, e.g. of another Linux
        dir.write("50-root.conf", "[Partition]\nType=root\nSizeMinBytes=4G\n");
        dir.write(
            "51-home.conf",
            "[Partition]\nType=home\nSizeMinBytes=4G\nCopyBlocks=\n",
        );
        // systemd-repart drops these if there is no space for them
        dir.write(
            "60-extra.conf",
            "[Partition]\nPriority=1\nSizeMinBytes=4G\nCopyBlocks=auto\n",
        );
        assert_eq!(install_size(&dir.0, &dir.0), 4 * GIB);
    }

    #[test]
    fn install_size_of_the_shipped_definitions_fits_next_to_an_existing_esp() {
        let definitions = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/definitions");
        let dir = TestDir::new("shipped");
        // A 500M ESP, followed by 9G of free space
        dir.disk(
            "vda",
            (501 * MIB + 9 * GIB) / 512,
            &[(2048, 500 * MIB / 512)],
        );

        let free = largest_free_region("vda", &dir.0).unwrap();
        let needed = install_size(&definitions, &dir.0);
        assert!(needed <= free, "{needed} > {free}");
        // A disk without room for the new system is still caught
        assert!(needed > 4 * GIB);
    }

    #[test]
    fn install_size_covers_the_copied_blocks() {
        let dir = TestDir::new("copy");
        dir.disk("loop7", 8 * GIB / 512, &[]);
        dir.write("sys-only.conf", "[Partition]\nCopyBlocks=/dev/loop7\n");
        assert_eq!(install_size(&dir.0, &dir.0), 8 * GIB);

        let image = dir.0.join("image.raw");
        fs::File::create(&image).unwrap().set_len(3 * GIB).unwrap();
        dir.write(
            "sys-only.conf",
            &format!(
                "[Partition]\nSizeMinBytes=1G\nCopyBlocks={}\n",
                image.display()
            ),
        );
        assert_eq!(install_size(&dir.0, &dir.0), 3 * GIB);
    }

    #[test]
    fn install_size_without_definitions_is_zero() {
        assert_eq!(
            install_size(Path::new("/nonexistent"), Path::new("/nonexistent")),
            0
        );
    }
}
