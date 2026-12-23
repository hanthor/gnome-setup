/* SPDX-License-Identifier: GPL-3.0-or-later */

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

/// Whether udev created this symlink for a USB-attached disk.
fn is_usb_symlink(symlink: &str) -> bool {
    symlink.starts_with("/dev/disk/by-id/usb-")
        || symlink
            .strip_prefix("/dev/disk/by-path/")
            // "-usbv2-" and "-usbv3-" are the variants with the USB revision
            .is_some_and(|path| path.contains("-usb-") || path.contains("-usbv"))
}

impl Disk {
    pub fn from_candidate_device(device: CandidateDevice) -> Option<Self> {
        let CandidateDevice {
            node,
            symlinks,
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

        let status = match fit.unwrap() {
            DeviceFit::ConflictingDiskLabelPresent => DiskStatus::UnsupportedPartitionTable,
            DeviceFit::InsufficientFreeSpace => DiskStatus::InsufficientFreeSpace,
            DeviceFit::DiskTooSmall => DiskStatus::TooSmall,
            DeviceFit::EnoughFreeSpace => {
                if current_size_bytes == Some(0i64) {
                    DiskStatus::Empty
                } else {
                    DiskStatus::DataDetected
                }
            }
        };

        // systemd reports the subsystem of the closest parent device, which is "scsi" for USB disks
        let subsystem = if symlinks.is_some_and(|links| links.iter().any(|l| is_usb_symlink(l))) {
            Some("usb".to_string())
        } else {
            subsystem
        };

        Some(
            glib::Object::builder()
                .property("node", node.unwrap())
                .property("subsystem", subsystem.as_ref().filter(|s| !s.is_empty()))
                .property("vendor", vendor.as_ref().filter(|s| !s.is_empty()))
                .property("model", model.as_ref().filter(|s| !s.is_empty()))
                .property("size", size_bytes.unwrap_or_default())
                .property("min-disk-size", minimal_size_bytes.unwrap_or_default())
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
) -> anyhow::Result<()> {
    let limit = luks::search_limit(Path::new(REPART_DEFINITIONS_DIR))
        .context("Failed to read the partition definitions")?;
    let Some(limit) = limit else {
        return Ok(());
    };
    let keep = keep.context("Failed to look for existing partitions")?;
    let disk = open_device(node).await?;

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
                if let Some(disk) = Disk::from_candidate_device(reply) {
                    add(disk);
                }
                continue;
            };

            match action {
                BlockDeviceAction::Ready => {}
                BlockDeviceAction::Add => {
                    if let Some(disk) = Disk::from_candidate_device(reply) {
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

        let node = disk.node();
        // Partitions that survive the installation aren't ours to change
        let keep = if erase {
            Ok(Vec::new())
        } else {
            luks::partitions(Path::new("/"), &node)
        };

        let mut result = Self::run(connection, disk, erase).await;

        if let Err(failure) = &mut result {
            if failure.disk_written && !crate::is_demo() {
                if let Err(error) = wipe_encrypted_volumes(&node, keep).await {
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
    ) -> Result<(), InstallError> {
        let node = disk.node();
        let mut disk_written = false;
        // The disk still has the state of the last attempt when retrying
        disk.set_install_progress(0);
        disk.set_install_phase(InstallPhase::WarmUp);
        let mut overall = OverallProgress::new(Path::new(REPART_DEFINITIONS_DIR));

        let mut stream = connection
            .run_with_progress(
                &node,                        // node
                &[REPART_DEFINITIONS_DIR],    // definitions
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

    fn icon_name(node: &str, subsystem: &str, symlinks: &[&str]) -> String {
        Disk::from_candidate_device(CandidateDevice {
            node: Some(node.into()),
            subsystem: Some(subsystem.into()),
            symlinks: Some(symlinks.iter().map(|s| s.to_string()).collect()),
            fit: Some(DeviceFit::EnoughFreeSpace),
            ..Default::default()
        })
        .unwrap()
        .icon_name()
    }

    #[test]
    fn usb_disks_get_the_usb_icon() {
        // systemd reports "scsi" as the subsystem of USB disks
        for symlink in [
            "/dev/disk/by-id/usb-QEMU_QEMU_HARDDISK_1-0000:00:04.0-1-0:0",
            "/dev/disk/by-path/pci-0000:00:14.0-usb-0:1:1.0-scsi-0:0:0:0",
            "/dev/disk/by-path/pci-0000:00:14.0-usbv3-0:1:1.0-scsi-0:0:0:0",
        ] {
            assert_eq!(
                icon_name("/dev/sda", "scsi", &[symlink]),
                "drive-harddisk-usb-symbolic",
                "{symlink}"
            );
        }
    }

    #[test]
    fn other_disks_do_not_get_the_usb_icon() {
        for (node, subsystem, symlink) in [
            ("/dev/vda", "virtio", "/dev/disk/by-path/pci-0000:04:00.0"),
            (
                "/dev/sda",
                "scsi",
                "/dev/disk/by-path/pci-0000:00:1f.2-ata-1",
            ),
            (
                "/dev/nvme0n1",
                "nvme",
                "/dev/disk/by-id/nvme-QEMU_NVMe_Ctrl_1",
            ),
            // The label is chosen by whoever formatted the disk
            ("/dev/sdb", "scsi", "/dev/disk/by-label/my-usb-backup"),
        ] {
            assert_eq!(
                icon_name(node, subsystem, &[symlink]),
                "drive-harddisk-symbolic",
                "{node}"
            );
        }
    }

    const COPYING: &str =
        r#"{"parameters":{"phase":"install_partitions","progress":43},"continues":true}"#;

    fn run(replies: &'static [&'static [&'static str]]) -> (Disk, bool) {
        let disk: Disk = glib::Object::builder().property("node", "/dev/vda").build();
        let (mut connection, _server) = fake_server(replies);
        let result = async_io::block_on(SysInstall::run(&mut connection, &disk, true));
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
    fn a_failed_install_tells_whether_the_disk_was_written() {
        const ERROR: &str = r#"{"error":"io.systemd.System","parameters":{"errnoName":"EIO"}}"#;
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
                async_io::block_on(SysInstall::run(&mut connection, &disk, true)).unwrap_err();
            assert_eq!(error.disk_written, disk_written);
            assert_eq!(
                error.to_string(),
                "systemd-sysinstall: io.systemd.System (EIO)"
            );
        }
    }
}
