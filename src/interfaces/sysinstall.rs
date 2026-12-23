/* SPDX-License-Identifier: GPL-3.0-or-later */

mod free_space;
mod progress;
mod systemd_sysinstall;
mod systemd_sysinstall_demo;

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::LazyLock;

use progress::OverallProgress;
use systemd_sysinstall_demo::SysInstallDemo;

use crate::config::REPART_DEFINITIONS_DIR;
use log::error;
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

/// Whether udev created this symlink for a USB-attached disk.
fn is_usb_symlink(symlink: &str) -> bool {
    symlink.starts_with("/dev/disk/by-id/usb-")
        || symlink
            .strip_prefix("/dev/disk/by-path/")
            // "-usbv2-" and "-usbv3-" are the variants with the USB revision
            .is_some_and(|path| path.contains("-usb-") || path.contains("-usbv"))
}

impl Disk {
    /// `free` is the largest free region of the device, if known, and `install_size` is the
    /// least space an installation needs.
    pub fn from_candidate_device(
        device: CandidateDevice,
        free: Option<u64>,
        install_size: u64,
    ) -> Option<Self> {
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
                } else if free.is_some_and(|free| free < install_size) {
                    // It only fits because systemd-repart would reuse existing partitions
                    DiskStatus::InsufficientFreeSpace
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
                .property(
                    "install-size",
                    i64::try_from(install_size).unwrap_or_default(),
                )
                .property("status", status)
                .build(),
        )
    }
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

    pub async fn install(&self, disk: &Disk, erase: bool) -> zlink::Result<()> {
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
            match result {
                Ok(progress) => {
                    if let Ok(progress) = progress {
                        let phase: InstallPhase = progress.phase.into();
                        disk.set_install_phase(phase);
                        // Only update the progress if sysinstall reported progress
                        if let Some(percent) = progress.progress {
                            let percent = overall.update(progress.object.as_deref(), percent);
                            disk.set_install_progress(percent);
                        }
                    } else {
                        error!("Received unexpected error during installation");
                    }
                }
                Err(zlink::Error::MissingParameters) => {
                    // SysInstall sends a empty reply once the installation is
                    // finished and zlink reports it as an error, so ignore it.
                }
                Err(error) => {
                    error!("Received unexpected error during installation: {error}");
                }
            }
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

    fn icon_name(node: &str, subsystem: &str, symlinks: &[&str]) -> String {
        let device = CandidateDevice {
            node: Some(node.into()),
            subsystem: Some(subsystem.into()),
            symlinks: Some(symlinks.iter().map(|s| s.to_string()).collect()),
            fit: Some(DeviceFit::EnoughFreeSpace),
            ..Default::default()
        };
        Disk::from_candidate_device(device, None, 0).unwrap().icon_name()
    }

    fn status(current_size_bytes: i64, free: Option<u64>) -> DiskStatus {
        let device = CandidateDevice {
            node: Some("/dev/vda".into()),
            fit: Some(DeviceFit::EnoughFreeSpace),
            current_size_bytes: Some(current_size_bytes),
            ..Default::default()
        };
        Disk::from_candidate_device(device, free, 1000).unwrap().status()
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
}
