/* SPDX-License-Identifier: GPL-3.0-or-later */

mod free_space;
mod luks;
mod progress;
mod systemd_sysinstall;
mod systemd_sysinstall_demo;

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use progress::OverallProgress;
use systemd_sysinstall_demo::SysInstallDemo;

use super::udisks::open_device;
use crate::config::REPART_DEFINITIONS_DIR;
use anyhow::{anyhow, Context};
use gtk::gio;
use log::{error, info};
use zlink::futures_util::StreamExt;

use crate::models::disk::{Disk, DiskStatus, InstallPhase};

use systemd_sysinstall::{
    BlockDeviceAction, CandidateDevice, DeviceFit, ProgressPhase, SysInstall as SysInstallTrait,
};

const SOCKET_PATH: &str = "/run/systemd/io.systemd.SysInstall";
const SYSFS_BLOCK_DIR: &str = "/sys/class/block";

static KERNEL_IAMGE_PATH: LazyLock<Option<String>> = LazyLock::new(|| {
    let file = match File::open("/etc/os-release") {
        Ok(file) => file,
        Err(error) => {
            error!("Failed to read /etc/os-release: {error}");
            return None;
        }
    };
    let reader = BufReader::new(file);
    let mut lines = reader.lines();

    loop {
        let line = match lines.next() {
            Some(Ok(line)) => line,
            Some(Err(error)) => {
                error!("Failed to read IMAGE_VERSION from /etc/os-release: {error}");
                return None;
            }
            None => {
                error!("Can't find IMAGE_VERSION in /etc/os-release");
                return None;
            }
        };

        let line = line.trim();

        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let mut parts = line.splitn(2, '=');
        let key = parts.next().unwrap().trim();
        let value = match parts.next() {
            Some(v) => v.trim(),
            None => continue,
        };

        if key == "IMAGE_VERSION" {
            let image_version = value.trim_matches(['"', '\'']);
            let kernel_image =
                format!("/var/lib/gnomeos/installer-esp/EFI/Linux/gnomeos_{image_version}.efi");

            log::debug!("Use kernel image at {kernel_image}");

            return Some(kernel_image);
        }
    }
});

impl Disk {
    /// `free` is the largest free region of the device, if known, and `install_size` is the
    /// least free space an installation next to existing partitions needs. The disk only gets
    /// that size if its free region is smaller, as it's just a lower bound.
    pub fn from_candidate_device(
        device: CandidateDevice,
        free: Option<u64>,
        install_size: u64,
    ) -> Option<Self> {
        let CandidateDevice {
            node,
            subsystem,
            vendor,
            model,
            size_bytes,
            fit,
            minimal_size_bytes,
            current_size_bytes,
            ..
        } = device;

        // Make sure this is a actual node
        if node.is_none() || fit.is_none() {
            return None;
        }

        let mut needed_size = 0;
        let status = match fit.unwrap() {
            DeviceFit::ConflictingDiskLabelPresent => DiskStatus::UnsupportedPartitionTable,
            DeviceFit::InsufficientFreeSpace => DiskStatus::InsufficientFreeSpace,
            DeviceFit::DiskTooSmall => DiskStatus::TooSmall,
            DeviceFit::EnoughFreeSpace => {
                if current_size_bytes == Some(0i64) {
                    DiskStatus::Empty
                } else if free.is_some_and(|free| free < install_size) {
                    // It only fits because systemd-repart would reuse existing partitions
                    needed_size = install_size;
                    DiskStatus::InsufficientFreeSpace
                } else {
                    DiskStatus::DataDetected
                }
            }
        };

        Some(
            glib::Object::builder()
                .property("node", node.unwrap())
                .property("subsystem", subsystem.as_ref().filter(|s| !s.is_empty()))
                .property("vendor", vendor.as_ref().filter(|s| !s.is_empty()))
                .property("model", model.as_ref().filter(|s| !s.is_empty()))
                .property("size", size_bytes.unwrap_or_default())
                .property("min-disk-size", minimal_size_bytes.unwrap_or_default())
                .property(
                    "install-size",
                    i64::try_from(needed_size).unwrap_or_default(),
                )
                .property("status", status)
                .build(),
        )
    }
}

/// Why an installation failed, and in which state it left the disk.
#[derive(Debug, thiserror::Error)]
#[error("{source:#}")]
pub struct InstallError {
    pub source: anyhow::Error,
    /// The installation got far enough to write to the disk
    pub disk_written: bool,
    /// The disk is encrypted, and may still unlock with the empty password
    pub empty_password_left: bool,
}

impl From<zlink::Error> for InstallError {
    fn from(error: zlink::Error) -> Self {
        Self {
            source: error.into(),
            disk_written: false,
            empty_password_left: false,
        }
    }
}

/// Make sure that nothing the failed installation left on `node` unlocks with the empty password
/// systemd-sysinstall enrolls. `keep` is the space of the partitions that aren't ours to change.
async fn wipe_encrypted_volumes(
    node: &str,
    keep: std::io::Result<Vec<Range<u64>>>,
    definitions: &str,
    open: impl AsyncFnOnce(&str) -> anyhow::Result<File>,
) -> anyhow::Result<()> {
    let limit = luks::search_limit(Path::new(definitions))
        .context("Failed to read the partition definitions")?;
    let Some(limit) = limit else {
        return Ok(());
    };
    let keep = keep.context("Failed to look for existing partitions")?;
    let disk = open(node).await?;

    let wiped = gio::spawn_blocking(move || luks::wipe_headers(&disk, keep, limit))
        .await
        .map_err(|_| anyhow!("The search for encrypted volumes panicked"))??;
    info!("Wiped {wiped} encrypted volumes from {node}");
    Ok(())
}

pub struct SysInstall {}

impl SysInstall {
    pub fn new() -> Self {
        Self {}
    }

    fn disk(device: CandidateDevice) -> Option<Disk> {
        let block = Path::new(SYSFS_BLOCK_DIR);
        // The demo devices don't exist, so don't mix them up with the disks of this machine
        let free = device
            .node
            .as_ref()
            .filter(|_| !crate::is_demo())
            .and_then(|node| free_space::largest_free_region(node, block));
        let install_size = free_space::install_size(Path::new(REPART_DEFINITIONS_DIR), block);

        Disk::from_candidate_device(device, free, install_size)
    }

    pub async fn candidate_devices(
        &self,
        add: impl Fn(Disk),
        remove: impl Fn(&str),
    ) -> zlink::Result<()> {
        let mut demo_server = if crate::is_demo() {
            Some(SysInstallDemo::run().await)
        } else {
            None
        };

        let connection = if let Some(ref mut demo_server) = demo_server {
            demo_server.connection()
        } else {
            &mut zlink::unix::connect(SOCKET_PATH).await?
        };

        let mut stream =
            connection.list_candidate_devices(&[REPART_DEFINITIONS_DIR], Some(true)).await?;

        while let Some(result) = stream.next().await {
            let reply = match result {
                Ok(Ok(reply)) => reply,
                Ok(Err(error)) => {
                    error!("Unexpected response while fetching candidate devices:  {error:?}");
                    continue;
                }
                Err(error) => {
                    error!("Connection to sysinstall failed: {error:?}");
                    continue;
                }
            };

            let Some(action) = reply.action.as_ref() else {
                if let Some(disk) = Self::disk(reply) {
                    add(disk);
                }
                continue;
            };

            match action {
                BlockDeviceAction::Ready => {}
                BlockDeviceAction::Add => {
                    if let Some(disk) = Self::disk(reply) {
                        add(disk);
                    }
                }
                BlockDeviceAction::Remove => {
                    if let Some(node) = reply.node {
                        remove(&node);
                    }
                }
            }
        }

        Ok(())
    }

    pub async fn install(&self, disk: &Disk, erase: bool) -> Result<(), InstallError> {
        if crate::is_demo() {
            // There is no real disk to clean up
            let mut demo_server = SysInstallDemo::run().await;
            let connection = demo_server.connection();
            return Self::run(connection, disk, erase, REPART_DEFINITIONS_DIR).await;
        }

        Self::run_and_clean_up(
            &mut zlink::unix::connect(SOCKET_PATH).await?,
            disk,
            erase,
            REPART_DEFINITIONS_DIR,
            Path::new("/"),
            open_device,
        )
        .await
    }

    /// Install to `disk`, and don't leave an encrypted volume that unlocks with the empty password
    /// behind if that fails.
    ///
    /// `root` is where sysfs is mounted below, and `open` opens the node of the disk for writing.
    async fn run_and_clean_up(
        connection: &mut zlink::unix::Connection,
        disk: &Disk,
        erase: bool,
        definitions: &str,
        root: &Path,
        open: impl AsyncFnOnce(&str) -> anyhow::Result<File>,
    ) -> Result<(), InstallError> {
        let node = disk.node();
        // Partitions that survive the installation aren't ours to change
        let keep = if erase {
            Ok(Vec::new())
        } else {
            luks::partitions(root, &node)
        };

        let mut result = Self::run(connection, disk, erase, definitions).await;

        if let Err(failure) = &mut result {
            if failure.disk_written {
                let wiped = wipe_encrypted_volumes(&node, keep, definitions, open).await;
                if let Err(error) = wiped {
                    error!("Failed to wipe the encrypted volumes from {node}: {error:#}");
                    failure.empty_password_left = true;
                }
            }
        }

        result
    }

    async fn run(
        connection: &mut zlink::unix::Connection,
        disk: &Disk,
        erase: bool,
        definitions: &str,
    ) -> Result<(), InstallError> {
        let node = disk.node();
        let mut disk_written = false;
        // The disk still has the state of the last attempt when retrying
        disk.set_install_progress(0);
        disk.set_install_phase(InstallPhase::WarmUp);
        let mut overall = OverallProgress::new(Path::new(definitions));

        let definitions = [definitions];
        let mut stream = connection
            .run_with_progress(
                &node,                        // node
                &definitions,                 // definitions
                erase,                        // erase
                KERNEL_IAMGE_PATH.as_deref(), // kernel_image
                true,                         // variables
                Some(true),                   // copy_locale
                Some(true),                   // copy_timezone
                Some(true),                   // copy_keymap
            )
            .await?;

        while let Some(result) = stream.next().await {
            let error = match result {
                Ok(Ok(progress)) => {
                    let phase: InstallPhase = progress.phase.into();
                    // Everything after the warm up works on the disk
                    disk_written |= !matches!(phase, InstallPhase::None | InstallPhase::WarmUp);
                    disk.set_install_phase(phase);
                    // Only update the progress if sysinstall reported progress
                    if let Some(percent) = progress.progress {
                        let percent = overall.update(progress.object.as_deref(), percent);
                        disk.set_install_progress(percent);
                    }
                    continue;
                }
                // SysInstall sends a empty reply once the installation is
                // finished and zlink reports it as an error, so ignore it.
                Err(zlink::Error::MissingParameters) => continue,
                Ok(Err(error)) => anyhow!("systemd-sysinstall: {error}"),
                Err(error) => anyhow!("systemd-sysinstall: {error}"),
            };

            return Err(InstallError {
                source: error,
                disk_written,
                empty_password_left: false,
            });
        }

        disk.set_install_phase(InstallPhase::Finished);
        disk.set_install_progress(100);

        Ok(())
    }
}

impl From<Option<ProgressPhase>> for InstallPhase {
    fn from(phase: Option<ProgressPhase>) -> Self {
        let Some(phase) = phase else {
            return InstallPhase::None;
        };
        match phase {
            ProgressPhase::ValidateBlockDevice
            | ProgressPhase::LoadCredentials
            | ProgressPhase::EncryptCredentials => InstallPhase::WarmUp,
            ProgressPhase::InstallPartitions => InstallPhase::CopyingPartition,
            ProgressPhase::Unknown => InstallPhase::None,
            ProgressPhase::MountPartitions
            | ProgressPhase::InstallKernel
            | ProgressPhase::InstallBootloader
            | ProgressPhase::UnmountPartitions => InstallPhase::InstallBootloader,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interfaces::fake_server::fake_server;

    use std::cell::Cell;

    use luks::tests::{add_partition, is_wiped, TempDir, MIB};

    const DEFINITIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/data/definitions");

    const COPYING: &str =
        r#"{"parameters":{"phase":"install_partitions","progress":43},"continues":true}"#;

    fn run(replies: &'static [&'static [&'static str]]) -> (Disk, bool) {
        let disk: Disk = glib::Object::builder().property("node", "/dev/vda").build();
        let (mut connection, _server) = fake_server(replies);
        let result = async_io::block_on(SysInstall::run(&mut connection, &disk, true, DEFINITIONS));
        (disk, result.is_ok())
    }

    #[test]
    fn a_failed_install_is_reported() {
        const REPLIES: [&[&[&str]]; 5] = [
            // One of the errors of the interface
            &[&[r#"{"error":"io.systemd.SysInstall.NoCandidateDevices","parameters":{}}"#]],
            // What systemd sends when a method returns an errno
            &[&[
                COPYING,
                r#"{"error":"io.systemd.System","parameters":{"origin":"linux","errno":5,"errnoName":"EIO"}}"#,
            ]],
            &[&[r#"{"error":"org.varlink.service.PermissionDenied","parameters":{}}"#]],
            // An error without parameters
            &[&[r#"{"error":"io.systemd.InteractiveAuthenticationRequired"}"#]],
            // The service dies during the installation
            &[&[COPYING]],
        ];
        for replies in REPLIES {
            let (disk, ok) = run(replies);
            assert!(!ok, "{replies:?}");
            assert_ne!(disk.install_phase(), InstallPhase::Finished, "{replies:?}");
        }
    }

    #[test]
    fn a_finished_install_succeeds() {
        const REPLIES: [&[&[&str]]; 3] = [
            &[&[COPYING, "{}"]],
            &[&[COPYING, r#"{"parameters":{}}"#]],
            // New phases may be added, and have to be ignored
            &[&[
                r#"{"parameters":{"phase":"polish_disk"},"continues":true}"#,
                COPYING,
                "{}",
            ]],
        ];
        for replies in REPLIES {
            let (disk, ok) = run(replies);
            assert!(ok, "{replies:?}");
            assert_eq!(disk.install_phase(), InstallPhase::Finished);
            assert_eq!(disk.install_progress(), 100);
        }
    }

    #[test]
    fn a_new_attempt_starts_from_the_beginning() {
        let disk: Disk = glib::Object::builder()
            .property("node", "/dev/vda")
            .property("install-phase", InstallPhase::CopyingPartition)
            .property("install-progress", 43i64)
            .build();
        // The service dies before it reports anything
        let (mut connection, _server) = fake_server(&[&[]]);
        let result = async_io::block_on(SysInstall::run(&mut connection, &disk, true, DEFINITIONS));
        assert!(result.is_err());
        assert_eq!(disk.install_phase(), InstallPhase::WarmUp);
        assert_eq!(disk.install_progress(), 0);
    }

    #[test]
    fn a_failed_install_tells_whether_the_disk_was_written() {
        const WARM_UP: &str =
            r#"{"parameters":{"phase":"validate_block_device"},"continues":true}"#;
        const REPLIES: [(&[&[&str]], bool); 2] = [
            (&[&[WARM_UP, ERROR]], false),
            (&[&[WARM_UP, COPYING, ERROR]], true),
        ];

        for (replies, disk_written) in REPLIES {
            let disk: Disk = glib::Object::builder().property("node", "/dev/vda").build();
            let (mut connection, _server) = fake_server(replies);
            let error =
                async_io::block_on(SysInstall::run(&mut connection, &disk, true, DEFINITIONS))
                    .unwrap_err();
            assert_eq!(error.disk_written, disk_written);
            assert_eq!(
                error.to_string(),
                "systemd-sysinstall: io.systemd.System (EIO)"
            );
        }
    }

    const ERROR: &str = r#"{"error":"io.systemd.System","parameters":{"errnoName":"EIO"}}"#;
    /// The installation fails while it works on the disk
    const FAILS_COPYING: &[&[&str]] = &[&[COPYING, ERROR]];

    /// An installation to a disk image, on which there are two LUKS headers: one in a partition
    /// that existed before, and one that the installation leaves behind.
    struct Target {
        dir: TempDir,
        image: File,
        disk: Disk,
        opened: Cell<bool>,
    }

    impl Target {
        const NODE: &str = "/dev/setuptest";
        const OLD: u64 = MIB;
        const NEW: u64 = 40 * MIB;

        fn new(name: &str) -> Self {
            let dir = TempDir::new(name);
            let image = dir.disk(100 * MIB, &[Self::OLD, Self::NEW]);
            add_partition(dir.path(), "setuptest", 1, Self::OLD, 20 * MIB);
            let disk = glib::Object::builder().property("node", Self::NODE).build();
            Self {
                dir,
                image,
                disk,
                opened: Cell::new(false),
            }
        }

        fn install(
            &self,
            replies: &'static [&'static [&'static str]],
            erase: bool,
            definitions: &str,
            image: anyhow::Result<File>,
        ) -> Result<(), InstallError> {
            let (mut connection, _server) = fake_server(replies);
            async_io::block_on(SysInstall::run_and_clean_up(
                &mut connection,
                &self.disk,
                erase,
                definitions,
                self.dir.path(),
                async |node: &str| {
                    assert_eq!(node, Self::NODE);
                    self.opened.set(true);
                    image
                },
            ))
        }

        fn image(&self) -> anyhow::Result<File> {
            Ok(self.image.try_clone()?)
        }

        /// Whether the old and the new header are wiped.
        fn wiped(&self) -> [bool; 2] {
            [Self::OLD, Self::NEW].map(|header| is_wiped(&self.image, header))
        }
    }

    #[test]
    fn a_failed_install_leaves_no_encrypted_volume() {
        let target = Target::new("install-erase");
        let error = target.install(FAILS_COPYING, true, DEFINITIONS, target.image()).unwrap_err();
        assert!(error.disk_written);
        assert!(!error.empty_password_left);
        // The failure of the installation is what the user gets to see
        assert!(error.to_string().contains("EIO"), "{error}");
        assert_eq!(target.wiped(), [true, true]);
    }

    #[test]
    fn a_failed_install_does_not_touch_the_partitions_that_were_there_before() {
        let target = Target::new("install-keep");
        // The partition of the installation shows up while it runs, and isn't one to keep
        target.disk.connect_install_phase_notify({
            let dir = target.dir.path().to_owned();
            move |disk| {
                if disk.install_phase() == InstallPhase::CopyingPartition {
                    add_partition(&dir, "setuptest", 2, Target::NEW, 20 * MIB);
                }
            }
        });

        let error = target.install(FAILS_COPYING, false, DEFINITIONS, target.image()).unwrap_err();
        assert_eq!(
            luks::partitions(target.dir.path(), Target::NODE).unwrap().len(),
            2
        );
        assert!(!error.empty_password_left);
        assert_eq!(target.wiped(), [false, true]);
    }

    #[test]
    fn a_failed_cleanup_is_reported() {
        let target = Target::new("install-open");
        let denied = Err(anyhow!("Not authorized"));
        let error = target.install(FAILS_COPYING, true, DEFINITIONS, denied).unwrap_err();
        assert!(target.opened.get());
        assert!(error.disk_written);
        assert!(error.empty_password_left);
        assert!(error.to_string().contains("EIO"), "{error}");

        // The disk can't be written
        let read_only = Ok(File::open(target.dir.path().join("disk")).unwrap());
        let error = target.install(FAILS_COPYING, true, DEFINITIONS, read_only).unwrap_err();
        assert!(error.empty_password_left);

        // It's unknown where the encrypted partition may be
        let error =
            target.install(FAILS_COPYING, true, "/nonexistent", target.image()).unwrap_err();
        assert!(error.empty_password_left);
        assert_eq!(target.wiped(), [false, false]);
    }

    #[test]
    fn nothing_is_wiped_when_the_partitions_to_keep_are_unknown() {
        let target = Target::new("install-unknown");
        std::fs::remove_dir_all(target.dir.path().join("sys")).unwrap();
        let error = target.install(FAILS_COPYING, false, DEFINITIONS, target.image()).unwrap_err();
        assert!(error.empty_password_left);
        assert_eq!(target.wiped(), [false, false]);
    }

    #[test]
    fn only_a_failure_after_writing_touches_the_disk() {
        const REPLIES: [(&[&[&str]], bool); 3] = [
            (&[&[ERROR]], false),
            (
                &[&[
                    r#"{"parameters":{"phase":"validate_block_device"},"continues":true}"#,
                    ERROR,
                ]],
                false,
            ),
            // The empty password is still needed to enroll the recovery key
            (&[&[COPYING, "{}"]], true),
        ];
        let target = Target::new("install-untouched");
        for (replies, succeeds) in REPLIES {
            let result = target.install(replies, true, DEFINITIONS, target.image());
            assert_eq!(result.is_ok(), succeeds, "{replies:?}");
            if let Err(error) = result {
                assert!(!error.disk_written, "{replies:?}");
                assert!(!error.empty_password_left, "{replies:?}");
            }
            assert!(!target.opened.get(), "{replies:?}");
            assert_eq!(target.wiped(), [false, false], "{replies:?}");
        }
    }

    #[test]
    fn a_failed_install_without_encryption_needs_no_cleanup() {
        let target = Target::new("install-plain");
        let definitions = target.dir.path().join("definitions");
        std::fs::create_dir(&definitions).unwrap();
        std::fs::write(definitions.join("root.conf"), "[Partition]\nType=root\n").unwrap();

        let definitions = definitions.to_str().unwrap();
        let error = target.install(FAILS_COPYING, true, definitions, target.image()).unwrap_err();
        assert!(error.disk_written);
        assert!(!error.empty_password_left);
        assert!(!target.opened.get());
    }

    fn disk(fit: DeviceFit, current_size_bytes: i64, free: Option<u64>) -> Disk {
        let device = CandidateDevice {
            node: Some("/dev/vda".into()),
            fit: Some(fit),
            current_size_bytes: Some(current_size_bytes),
            ..Default::default()
        };
        Disk::from_candidate_device(device, free, 1000).unwrap()
    }

    fn status(current_size_bytes: i64, free: Option<u64>) -> DiskStatus {
        disk(DeviceFit::EnoughFreeSpace, current_size_bytes, free).status()
    }

    #[test]
    fn disk_filled_by_an_earlier_install_has_insufficient_free_space() {
        // systemd-repart reuses the old partitions, so systemd reports that the installation fits
        assert_eq!(status(5000, Some(35)), DiskStatus::InsufficientFreeSpace);
        assert_eq!(status(5000, Some(999)), DiskStatus::InsufficientFreeSpace);
    }

    #[test]
    fn disk_with_enough_or_unknown_free_space_offers_the_free_space() {
        assert_eq!(status(5000, Some(1000)), DiskStatus::DataDetected);
        assert_eq!(status(5000, None), DiskStatus::DataDetected);
        assert_eq!(status(0, Some(5000)), DiskStatus::Empty);
    }

    #[test]
    fn needed_size_is_only_given_if_setup_rejects_the_free_space() {
        let rejected_by_setup = disk(DeviceFit::EnoughFreeSpace, 5000, Some(999));
        assert_eq!(rejected_by_setup.install_size(), 1000);

        // systemd also needs space for partitions that the size doesn't count, so it could ask
        // for less than what is already free
        for free in [None, Some(35), Some(6000)] {
            let rejected_by_systemd = disk(DeviceFit::InsufficientFreeSpace, 5000, free);
            assert_eq!(rejected_by_systemd.install_size(), 0, "{free:?} free");
        }
        assert_eq!(
            disk(DeviceFit::EnoughFreeSpace, 5000, None).install_size(),
            0
        );
    }
}
