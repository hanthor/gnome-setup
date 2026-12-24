/* SPDX-License-Identifier: GPL-3.0-or-later */

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;

/// Turns the per-partition progress of systemd-sysinstall into the progress of
/// the whole installation.
///
/// SysInstall names the repart definition it is copying in each update, but not
/// its size, so the sizes are taken from the definitions.
#[derive(Debug, Default)]
pub struct OverallProgress {
    /// File name of the definition and size of each copied partition, in the
    /// order repart copies them.
    partitions: Vec<(OsString, u64)>,
    percent: i64,
}

impl OverallProgress {
    pub fn new(definitions: &Path) -> Self {
        let partitions: Vec<(OsString, Option<u64>)> = definition_files(definitions)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|(name, definition)| Some((name, copy_size(&definition)?)))
            .collect();

        // Without all sizes there is nothing to weight by, so count partitions
        let all_known = partitions.iter().all(|(_, size)| size.is_some());
        let partitions = partitions
            .into_iter()
            .map(|(name, size)| (name, size.filter(|_| all_known).unwrap_or(1)))
            .collect();

        Self {
            partitions,
            percent: 0,
        }
    }

    /// Returns the overall percentage, which never decreases, when the
    /// partition defined by `object` is at `percent`.
    pub fn update(&mut self, object: Option<&str>, percent: i64) -> i64 {
        let percent = percent.clamp(0, 100);
        let current = object
            .and_then(|object| Path::new(object).file_name())
            .and_then(|name| self.partitions.iter().position(|(n, _)| n == name));

        let overall = if let Some(current) = current {
            let size = |(_, size): &(OsString, u64)| u128::from(*size);
            let total: u128 = self.partitions.iter().map(size).sum();
            let before: u128 = self.partitions[..current].iter().map(size).sum();
            let copied = before * 100 + size(&self.partitions[current]) * percent as u128;
            (copied / total) as i64
        } else {
            percent
        };

        self.percent = self.percent.max(overall);
        self.percent
    }
}

/// File name and content of the definitions, in the order repart handles them.
pub fn definition_files(definitions: &Path) -> io::Result<Vec<(OsString, String)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(definitions)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "conf") {
            let name = path.file_name().unwrap_or_default().to_owned();
            files.push((name, fs::read_to_string(&path)?));
        }
    }
    files.sort();
    Ok(files)
}

/// The value of `key` in a definition, unless it is empty.
pub fn definition_value<'a>(definition: &'a str, key: &str) -> Option<&'a str> {
    definition
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(k, _)| k.trim() == key)
        .map(|(_, value)| value.trim())
        .next_back()
        .filter(|value| !value.is_empty())
}

/// Returns `None` if repart doesn't copy blocks into the partition, and
/// `Some(None)` if it does but the size is unknown.
fn copy_size(definition: &str) -> Option<Option<u64>> {
    let value = |key| definition_value(definition, key);

    let source = value("CopyBlocks")?;
    let size = source_size(Path::new(source))
        .or_else(|| value("SizeMinBytes").and_then(parse_size))
        .filter(|size| *size > 0);
    Some(size)
}

/// Size of the file or block device `CopyBlocks=` refers to.
pub fn source_size(source: &Path) -> Option<u64> {
    // This also excludes `CopyBlocks=auto`
    if !source.is_absolute() {
        return None;
    }

    let source = source.canonicalize().ok()?;
    let metadata = source.metadata().ok()?;
    if metadata.file_type().is_block_device() {
        // Opening the device needs privileges, sysfs doesn't. The unit is
        // always 512 bytes, regardless of the sector size.
        let path = Path::new("/sys/class/block").join(source.file_name()?).join("size");
        let sectors: u64 = fs::read_to_string(path).ok()?.trim().parse().ok()?;
        Some(sectors * 512)
    } else {
        metadata.is_file().then_some(metadata.len())
    }
}

/// Parses a size like systemd does, with suffixes to the base of 1024.
pub fn parse_size(size: &str) -> Option<u64> {
    let size = size.strip_suffix('B').unwrap_or(size);
    let (number, shift) = match size.chars().next_back()? {
        'K' => (&size[..size.len() - 1], 10),
        'M' => (&size[..size.len() - 1], 20),
        'G' => (&size[..size.len() - 1], 30),
        'T' => (&size[..size.len() - 1], 40),
        _ => (size, 0),
    };
    number.trim().parse::<u64>().ok()?.checked_mul(1 << shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::path::PathBuf;

    struct Definitions(PathBuf);

    impl Definitions {
        fn new(name: &str, files: &[(&str, &str)]) -> Self {
            let dir =
                std::env::temp_dir().join(format!("gnome-setup-{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            for (file, content) in files {
                fs::write(dir.join(file), content).unwrap();
            }
            Self(dir)
        }

        fn progress(&self) -> OverallProgress {
            OverallProgress::new(&self.0)
        }

        fn object(&self, file: &str) -> String {
            self.0.join(file).to_str().unwrap().to_owned()
        }
    }

    impl Drop for Definitions {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn progress_is_weighted_by_size_and_never_decreases() {
        let defs = Definitions::new(
            "weighted",
            &[
                (
                    "02-esp.conf",
                    "[Partition]\nCopyBlocks=auto\nSizeMinBytes=1G\n",
                ),
                (
                    "03-boot.conf",
                    "[Partition]\nCopyBlocks=auto\nSizeMinBytes=1024M\n",
                ),
                (
                    "04-root.conf",
                    "[Partition]\nCopyBlocks=auto\nSizeMinBytes=8G\n",
                ),
                // Not copied, so repart reports no progress for it
                (
                    "05-empty.conf",
                    "[Partition]\nSizeMinBytes=100G\n#CopyBlocks=auto\n",
                ),
            ],
        );
        let mut progress = defs.progress();

        let updates = [
            ("02-esp.conf", 0, 0),
            ("02-esp.conf", 50, 5),
            // repart limits the rate of updates, so 100% might never be sent
            ("02-esp.conf", 97, 9),
            ("03-boot.conf", 0, 10),
            ("03-boot.conf", 100, 20),
            ("04-root.conf", 0, 20),
            ("04-root.conf", 50, 60),
            ("04-root.conf", 100, 100),
        ];
        for (file, percent, expected) in updates {
            assert_eq!(
                progress.update(Some(&defs.object(file)), percent),
                expected,
                "{file} at {percent}%"
            );
        }
    }

    #[test]
    fn size_of_the_copied_file_wins_over_the_partition_size() {
        let defs = Definitions::new("source", &[("small.raw", "x"), ("large.raw", "xxx")]);
        for (file, source) in [("1.conf", "small.raw"), ("2.conf", "large.raw")] {
            let content = format!(
                "[Partition]\nCopyBlocks={}\nSizeMinBytes=1G\n",
                defs.object(source)
            );
            fs::write(defs.0.join(file), content).unwrap();
        }
        let mut progress = defs.progress();

        assert_eq!(progress.update(Some(&defs.object("1.conf")), 100), 25);
        assert_eq!(progress.update(Some(&defs.object("2.conf")), 0), 25);
        assert_eq!(progress.update(Some(&defs.object("2.conf")), 100), 100);
    }

    #[test]
    fn partitions_weigh_the_same_if_a_size_is_unknown() {
        let defs = Definitions::new(
            "unknown",
            &[
                ("1.conf", "[Partition]\nCopyBlocks=auto\nSizeMinBytes=1G\n"),
                ("2.conf", "[Partition]\nCopyBlocks=auto\n"),
            ],
        );
        let mut progress = defs.progress();

        assert_eq!(progress.update(Some(&defs.object("1.conf")), 100), 50);
        assert_eq!(progress.update(Some(&defs.object("2.conf")), 50), 75);
    }

    #[test]
    fn never_decreases_without_definitions() {
        let mut progress = OverallProgress::new(Path::new("/nonexistent"));

        assert_eq!(progress.update(None, 60), 60);
        assert_eq!(progress.update(None, 0), 60);
        assert_eq!(progress.update(Some("/nonexistent/1.conf"), 70), 70);
    }
}
