/* SPDX-License-Identifier: GPL-3.0-or-later */

use std::collections::HashMap;
use std::fs::File;
use std::os::fd::OwnedFd;

use anyhow::Context;
use zbus::zvariant::{self, OwnedObjectPath, Value};
use zbus::{proxy, Result};

#[proxy(
    interface = "org.freedesktop.UDisks2.Manager",
    default_service = "org.freedesktop.UDisks2",
    default_path = "/org/freedesktop/UDisks2/Manager"
)]
trait UDisksManager {
    fn resolve_device(
        &self,
        devspec: HashMap<&str, Value<'_>>,
        options: HashMap<&str, Value<'_>>,
    ) -> Result<Vec<OwnedObjectPath>>;
}

#[proxy(
    interface = "org.freedesktop.UDisks2.Block",
    default_service = "org.freedesktop.UDisks2"
)]
trait UDisksBlock {
    fn open_device(
        &self,
        mode: &str,
        options: HashMap<&str, Value<'_>>,
    ) -> Result<zvariant::OwnedFd>;
}

/// Open the block device `node` for reading and writing, which Setup isn't privileged to do itself.
pub async fn open_device(node: &str) -> anyhow::Result<File> {
    open_device_on(&zbus::Connection::system().await?, node).await
}

async fn open_device_on(connection: &zbus::Connection, node: &str) -> anyhow::Result<File> {
    let options = || HashMap::from([("auth.no_user_interaction", Value::from(true))]);

    let devices = UDisksManagerProxy::new(connection)
        .await?
        .resolve_device(HashMap::from([("path", Value::from(node))]), options())
        .await?;
    let device = devices.first().with_context(|| format!("UDisks doesn't know {node}"))?;

    let fd = UDisksBlockProxy::new(connection, device)
        .await?
        .open_device("rw", options())
        .await?;
    Ok(File::from(OwnedFd::from(fd)))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::Read;
    use std::os::unix::net::UnixStream;

    use zbus::zvariant::OwnedValue;
    use zbus::{connection, fdo, interface};
    use zlink::futures_util::try_join;

    const PATH: &str = "/org/freedesktop/UDisks2/block_devices/vda";

    struct Manager;

    #[interface(name = "org.freedesktop.UDisks2.Manager")]
    impl Manager {
        fn resolve_device(
            &self,
            devspec: HashMap<String, OwnedValue>,
            _options: HashMap<String, OwnedValue>,
        ) -> Vec<OwnedObjectPath> {
            let known = devspec.get("path").is_some_and(|path| **path == Value::from("/dev/vda"));
            known.then(|| PATH.try_into().unwrap()).into_iter().collect()
        }
    }

    struct Block;

    #[interface(name = "org.freedesktop.UDisks2.Block")]
    impl Block {
        fn open_device(
            &self,
            mode: &str,
            options: HashMap<String, OwnedValue>,
        ) -> fdo::Result<zvariant::OwnedFd> {
            assert_eq!(mode, "rw");
            assert_eq!(*options["auth.no_user_interaction"], Value::from(true));
            Ok(OwnedFd::from(File::open("/proc/self/comm").unwrap()).into())
        }
    }

    #[test]
    fn devices_are_opened_through_udisks() {
        let (client, server) = UnixStream::pair().unwrap();
        async_io::block_on(async {
            let server = connection::Builder::unix_stream(server)
                .server("0123456789abcdef0123456789abcdef")
                .unwrap()
                .p2p()
                .serve_at("/org/freedesktop/UDisks2/Manager", Manager)
                .unwrap()
                .serve_at(PATH, Block)
                .unwrap()
                .build();
            let client = connection::Builder::unix_stream(client).p2p().build();
            let (_server, client) = try_join!(server, client).unwrap();

            let mut content = String::new();
            let mut device = open_device_on(&client, "/dev/vda").await.unwrap();
            device.read_to_string(&mut content).unwrap();
            assert!(!content.is_empty());

            assert!(open_device_on(&client, "/dev/vdb").await.is_err());
        });
    }
}
