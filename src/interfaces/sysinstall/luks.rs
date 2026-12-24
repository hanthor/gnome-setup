/* SPDX-License-Identifier: GPL-3.0-or-later */

//! Removes the encrypted volumes a failed installation left on the disk.
//!
//! systemd-repart formats and fills the new partitions first, and writes the partition table last.
//! Most failures therefore leave a LUKS header behind that no partition points to, so this looks
//! for the headers on the disk itself.

use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom};
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::Path;

use super::progress::{definition_files, definition_value, parse_size, source_size};

/// What the first and the second copy of a LUKS2 header start with
const MAGICS: [&[u8]; 2] = [b"LUKS\xba\xbe", b"SKUL\xba\xbe"];
/// Repart aligns partitions to this
const GRAIN: u64 = 4096;
/// LUKS2 takes this much for both copies of the header and the key slots
const METADATA_SIZE: u64 = 16 << 20;
/// Space for the partition table, at both ends of the disk
const TABLE_SIZE: u64 = 1 << 20;
const CHUNK_SIZE: u64 = 4 << 20;

/// How far behind the start of the space it partitions repart puts the last encrypted partition
/// at most, or `None` if it doesn't encrypt any. `u64::MAX` means that there is no limit.
pub fn search_limit(definitions: &Path) -> io::Result<Option<u64>> {
    let mut limit = None;
    let mut end = TABLE_SIZE;
    // Repart places the partitions in this order
    for (_, definition) in definition_files(definitions)? {
        let encrypt = definition_value(&definition, "Encrypt").unwrap_or("off");
        if !["off", "no", "false", "0"].contains(&encrypt) {
            limit = Some(end);
        }
        end = end.saturating_add(max_size(&definition)).saturating_add(GRAIN);
    }
    Ok(limit)
}

/// The most space repart gives to a partition, including the padding after it.
fn max_size(definition: &str) -> u64 {
    let value = |key| definition_value(definition, key);
    let size = |key| value(key).map(|size| parse_size(size).unwrap_or(u64::MAX));

    let padding = match size("PaddingMaxBytes") {
        None if value("PaddingWeight").is_some() => u64::MAX,
        max => max.unwrap_or(0).max(size("PaddingMinBytes").unwrap_or(0)),
    };
    // The minimum and the copied data win over the maximum. `CopyBlocks=auto` copies a partition of
    // the running system, which was made with the same limits.
    let source = value("CopyBlocks").and_then(|source| source_size(Path::new(source)));
    size("SizeMaxBytes")
        .unwrap_or(u64::MAX)
        .max(size("SizeMinBytes").unwrap_or(0))
        .max(source.unwrap_or(0))
        .saturating_add(padding)
}

/// The space the partitions on `disk` take up, in bytes, from the sysfs below `root`.
pub fn partitions(root: &Path, disk: &str) -> io::Result<Vec<Range<u64>>> {
    let disk = fs::canonicalize(disk).unwrap_or_else(|_| disk.into());
    let sysfs = root.join("sys/class/block").join(disk.file_name().unwrap_or_default());

    let mut partitions = Vec::new();
    for entry in fs::read_dir(sysfs)? {
        let partition = entry?.path();
        if !partition.join("partition").exists() {
            continue;
        }
        // The unit is always 512 bytes, regardless of the sector size
        let bytes = |attribute| -> io::Result<u64> {
            let sectors = fs::read_to_string(partition.join(attribute))?;
            let sectors: u64 = sectors.trim().parse().map_err(io::Error::other)?;
            Ok(sectors * 512)
        };
        let start = bytes("start")?;
        partitions.push(start..start + bytes("size")?);
    }
    Ok(partitions)
}

/// The parts of a disk with `size` bytes that are outside of `keep`.
fn free_areas(size: u64, mut keep: Vec<Range<u64>>) -> Vec<Range<u64>> {
    let end = size.saturating_sub(TABLE_SIZE);
    keep.sort_by_key(|range| range.start);
    keep.push(end..end);

    let mut areas = Vec::new();
    let mut start = 0;
    for range in keep {
        if start < range.start.min(end) {
            areas.push(start..range.start.min(end));
        }
        start = start.max(range.end);
    }
    areas
}

/// Overwrite every LUKS header on `disk` that is outside of `keep`, and starts at most `limit`
/// bytes into the space there. Returns how many it found.
///
/// Without its header and key slots nothing unlocks the volume anymore.
pub fn wipe_headers(mut disk: &File, keep: Vec<Range<u64>>, limit: u64) -> io::Result<usize> {
    let size = disk.seek(SeekFrom::End(0))?;
    let mut buffer = vec![0; CHUNK_SIZE as usize];
    let mut found = 0;

    for area in free_areas(size, keep) {
        let mut offset = area.start.next_multiple_of(GRAIN);
        // The last header may start right at the limit
        let end = area.start.saturating_add(limit).saturating_add(2 * GRAIN).min(area.end);

        while offset < end {
            let chunk = &mut buffer[..CHUNK_SIZE.min(end - offset) as usize];
            disk.read_exact_at(chunk, offset)?;

            let header = chunk
                .chunks(GRAIN as usize)
                .position(|block| MAGICS.iter().any(|magic| block.starts_with(magic)));
            let Some(header) = header else {
                offset += chunk.len() as u64;
                continue;
            };

            offset += header as u64 * GRAIN;
            let header_end = area.end.min(offset + METADATA_SIZE);
            chunk.fill(0);
            while offset < header_end {
                let zeros = &chunk[..(chunk.len() as u64).min(header_end - offset) as usize];
                disk.write_all_at(zeros, offset)?;
                offset += zeros.len() as u64;
            }
            found += 1;
        }
    }

    if found > 0 {
        disk.sync_all()?;
    }
    Ok(found)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    use std::path::PathBuf;

    pub const MIB: u64 = 1 << 20;

    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("gnome-setup-luks-{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }

        /// A sparse disk without a partition table, with LUKS2 headers at `headers`.
        pub fn disk(&self, size: u64, headers: &[u64]) -> File {
            let disk = File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(self.0.join("disk"))
                .unwrap();
            disk.set_len(size).unwrap();
            for header in headers {
                disk.write_all_at(MAGICS[0], *header).unwrap();
                disk.write_all_at(MAGICS[1], header + 0x4000).unwrap();
                disk.write_all_at(b"key slot", header + 0x8000).unwrap();
            }
            disk
        }

        fn definitions(&self, definitions: &[&str]) -> Option<u64> {
            for (number, definition) in definitions.iter().enumerate() {
                let definition = format!("[Partition]\n{definition}");
                fs::write(self.0.join(format!("{number}.conf")), definition).unwrap();
            }
            search_limit(&self.0).unwrap()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Adds a partition of `disk` to the sysfs below `root`.
    pub fn add_partition(root: &Path, disk: &str, number: u64, start: u64, size: u64) {
        let partition = root.join("sys/class/block").join(disk).join(format!("{disk}{number}"));
        fs::create_dir_all(&partition).unwrap();
        for (attribute, value) in [
            ("partition", number),
            ("start", start / 512),
            ("size", size / 512),
        ] {
            fs::write(partition.join(attribute), format!("{value}\n")).unwrap();
        }
    }

    fn is_zero(disk: &File, offset: u64) -> bool {
        let mut block = [0; 8];
        disk.read_exact_at(&mut block, offset).unwrap();
        block == [0; 8]
    }

    pub fn is_wiped(disk: &File, header: u64) -> bool {
        [0, 0x4000, 0x8000].iter().all(|offset| is_zero(disk, header + offset))
    }

    #[test]
    fn headers_without_a_partition_table_are_wiped() {
        let dir = TempDir::new("no-table");
        // At the start of a chunk, in the last block of one, and in the middle
        let headers = [MIB, 32 * MIB - GRAIN, 60 * MIB + 3 * GRAIN];
        let disk = dir.disk(100 * MIB, &headers);
        let data = headers[2] + METADATA_SIZE;
        disk.write_all_at(b"the data", data).unwrap();

        assert_eq!(wipe_headers(&disk, vec![], u64::MAX).unwrap(), 3);
        for header in headers {
            assert!(is_wiped(&disk, header), "{header}");
        }
        assert!(!is_zero(&disk, data));
        assert_eq!(wipe_headers(&disk, vec![], u64::MAX).unwrap(), 0);
    }

    #[test]
    fn a_header_of_which_only_the_second_copy_is_left_is_wiped() {
        let dir = TempDir::new("second-copy");
        let disk = dir.disk(64 * MIB, &[MIB]);
        disk.write_all_at(&[0; 8], MIB).unwrap();

        assert_eq!(wipe_headers(&disk, vec![], u64::MAX).unwrap(), 1);
        assert!(is_wiped(&disk, MIB));
    }

    #[test]
    fn partitions_the_user_keeps_are_not_touched() {
        let dir = TempDir::new("keep");
        // The one in the middle is less than the size of the metadata away from a partition
        let headers = [MIB, 30 * MIB, 40 * MIB];
        let disk = dir.disk(100 * MIB, &headers);
        let keep = vec![40 * MIB..80 * MIB, MIB..30 * MIB];

        assert_eq!(wipe_headers(&disk, keep, u64::MAX).unwrap(), 1);
        assert!(is_wiped(&disk, headers[1]));
        for kept in [headers[0], headers[2]] {
            for offset in [0, 0x4000, 0x8000] {
                assert!(!is_zero(&disk, kept + offset), "{kept} + {offset}");
            }
        }
    }

    #[test]
    fn the_search_covers_the_limit_in_every_free_area() {
        let dir = TempDir::new("limit");
        let limit = 8 * MIB;
        let headers = [limit, 50 * MIB + limit];
        let disk = dir.disk(100 * MIB, &headers);

        let keep = Vec::from_iter([30 * MIB..40 * MIB, 40 * MIB..50 * MIB]);
        assert_eq!(wipe_headers(&disk, keep, limit).unwrap(), 2);
        for header in headers {
            assert!(is_wiped(&disk, header), "{header}");
        }
    }

    #[test]
    fn a_disk_that_can_not_be_written_is_an_error() {
        let dir = TempDir::new("read-only");
        dir.disk(64 * MIB, &[MIB]);
        let disk = File::open(dir.0.join("disk")).unwrap();

        assert!(wipe_headers(&disk, vec![], u64::MAX).is_err());
    }

    #[test]
    fn free_areas_leave_out_partitions_and_the_backup_table() {
        assert_eq!(free_areas(0, vec![]), []);
        assert_eq!(
            // Overlapping, like an extended partition and the logical ones inside
            free_areas(
                10 * MIB,
                vec![4 * MIB..5 * MIB, MIB..6 * MIB, 8 * MIB..10 * MIB]
            ),
            [0..MIB, 6 * MIB..8 * MIB]
        );
    }

    #[test]
    fn the_limit_adds_up_what_is_in_front_of_the_encrypted_partition() {
        const ROOT: &str = "Encrypt=key-file+tpm2\n";

        let dir = TempDir::new("definitions");
        let small = "SizeMinBytes=5M\nSizeMaxBytes=10M\n";
        let limit = dir.definitions(&[small, "SizeMaxBytes=1M\nPaddingMaxBytes=2M\n", ROOT]);
        assert_eq!(limit, Some(14 * MIB + 2 * GRAIN));

        // The minimum wins
        let limit = dir.definitions(&["SizeMinBytes=20M\nSizeMaxBytes=10M\n", small, ROOT]);
        assert_eq!(limit, Some(31 * MIB + 2 * GRAIN));

        for unlimited in ["SizeMinBytes=5M\n", "SizeMaxBytes=1M\nPaddingWeight=1\n"] {
            let limit = dir.definitions(&[unlimited, small, ROOT]);
            assert_eq!(limit, Some(u64::MAX), "{unlimited}");
        }

        assert_eq!(dir.definitions(&[small, small, "Encrypt=off\n"]), None);
    }

    #[test]
    fn the_shipped_definitions_limit_the_search() {
        let definitions = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/definitions");
        let limit = search_limit(&definitions).unwrap().expect("root is encrypted");
        assert!((9 << 30..10 << 30).contains(&limit), "{limit}");
    }

    #[test]
    fn missing_definitions_are_an_error() {
        assert!(search_limit(Path::new("/nonexistent")).is_err());
    }

    #[test]
    fn partitions_are_read_from_sysfs() {
        let dir = TempDir::new("sysfs");
        fs::create_dir_all(dir.0.join("sys/class/block/setuptest/queue")).unwrap();
        add_partition(&dir.0, "setuptest", 1, MIB, MIB / 2);
        add_partition(&dir.0, "setuptest", 2, 2 * MIB, 4 * MIB);

        let mut partitions = partitions(&dir.0, "/dev/setuptest").unwrap();
        partitions.sort_by_key(|range| range.start);
        assert_eq!(partitions, [MIB..MIB + MIB / 2, 2 * MIB..6 * MIB]);
    }
}
