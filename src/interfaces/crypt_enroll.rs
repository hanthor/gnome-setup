/* SPDX-License-Identifier: GPL-3.0-or-later */

mod systemd_crypt_enroll;

use std::path::PathBuf;

use anyhow::{anyhow, bail, ensure};
use log::info;
use zlink::futures_util::StreamExt;

use systemd_crypt_enroll::{CryptEnroll as CryptEnrollTrait, EnrollMechanism};

const SOCKET_PATH: &str = "/run/systemd/io.systemd.CryptEnroll";

#[derive(Debug)]
pub struct CryptEnroll {
    socket: PathBuf,
}

impl CryptEnroll {
    pub fn new() -> Self {
        Self::with_socket(SOCKET_PATH)
    }

    pub fn with_socket(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub async fn make_recovery_key(&self) -> anyhow::Result<String> {
        // TODO: Would be nice to have a demo implementation for the crytpenroll interface
        if crate::is_demo() {
            return Ok(
                "dehgheth-gntevib-lnlijjfc-neerulnn-nndflbbi-bdlhgvg-unvfldlv-lcrcfnbg".to_string(),
            );
        }

        let mut connection = zlink::unix::connect(&self.socket).await?;
        Self::make(&mut connection).await
    }

    async fn make(connection: &mut zlink::unix::Connection) -> anyhow::Result<String> {
        let result = connection
            .make_recovery_key()
            .await?
            .map_err(|error| anyhow!("Failed to generate a recovery key: {error}"))?;

        Ok(result.recovery_key.to_string())
    }

    /// Enroll the recovery key and wipe the empty password SysInstall enrolled.
    ///
    /// After an error the disk may still unlock with the empty password. It's fine to call this
    /// again then, with the same key.
    pub async fn enroll_recovery_key(&self, node: &str, recovery_key: &str) -> anyhow::Result<()> {
        // TODO: Would be nice to have a demo implementation for the crytpenroll interface
        if crate::is_demo() {
            info!("Not enrolling a recovery key since setup is run in demo mode");
            return Ok(());
        }

        let mut connection = zlink::unix::connect(&self.socket).await?;
        Self::enroll(&mut connection, node, recovery_key).await
    }

    async fn enroll(
        connection: &mut zlink::unix::Connection,
        node: &str,
        recovery_key: &str,
    ) -> anyhow::Result<()> {
        // TODO: Use empty slot once https://github.com/systemd/systemd/pull/42645 is merged
        let wipe_slots = Self::password_slots(connection, node).await?;
        ensure!(
            !wipe_slots.is_empty(),
            "Found no key slot with a password on {node}"
        );

        connection
            .enroll(
                node,                       // node
                &EnrollMechanism::Recovery, // mechanism
                Some(recovery_key),         // recovery_key
                // We enroll an empty password via SysInstall
                Some(""),                  // unlock_password
                Some(wipe_slots.as_ref()), // wipe_slots
            )
            .await?
            .map_err(|error| anyhow!("Failed to enroll the recovery key on {node}: {error}"))?;

        Ok(())
    }

    async fn password_slots(
        connection: &mut zlink::unix::Connection,
        node: &str,
    ) -> anyhow::Result<Vec<i64>> {
        let mut slots = Vec::with_capacity(1);
        let mut stream = connection.list_slots(node).await?;
        while let Some(result) = stream.next().await {
            match result {
                Ok(Ok(reply)) => {
                    if reply.r#type == Some(EnrollMechanism::Password) {
                        slots.extend(reply.slot);
                    }
                }
                // The list may end with an empty reply, which zlink reports as an error
                Err(zlink::Error::MissingParameters) => break,
                Ok(Err(error)) => bail!("Failed to list the key slots of {node}: {error}"),
                Err(error) => return Err(error.into()),
            }
        }
        Ok(slots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interfaces::fake_server::fake_server;

    const TPM2_SLOT: &str = r#"{"parameters":{"slot":0,"type":"tpm2"},"continues":true}"#;
    const PASSWORD_SLOT: &str = r#"{"parameters":{"slot":1,"type":"password"},"continues":true}"#;
    const ENROLLED: &str =
        r#"{"parameters":{"slot":2,"wipedSlots":[1],"recoveryKey":"dehg-gntv"}}"#;
    // An error of the interface, what systemd sends for an errno, and one without parameters
    const FOREIGN: &str =
        r#"{"error":"io.systemd.CryptEnroll.VolumeUnderForeignManagement","parameters":{}}"#;
    const EIO: &str = r#"{"error":"io.systemd.System","parameters":{"errno":5,"errnoName":"EIO"}}"#;
    const NOT_AUTHORIZED: &str = r#"{"error":"io.systemd.InteractiveAuthenticationRequired"}"#;

    /// The error of enrolling a recovery key, if any, and the calls the server received.
    fn enroll(replies: &'static [&'static [&'static str]]) -> (Option<String>, Vec<String>) {
        let (mut connection, server) = fake_server(replies);
        let result = async_io::block_on(CryptEnroll::enroll(
            &mut connection,
            "/dev/vda2",
            "dehg-gntv",
        ));
        drop(connection);
        (
            result.err().map(|error| error.to_string()),
            server.join().unwrap(),
        )
    }

    #[test]
    fn a_failed_recovery_key_generation_is_reported() {
        const REPLIES: [(&[&[&str]], &str); 5] = [
            (&[&[FOREIGN]], "VolumeUnderForeignManagement"),
            (
                &[&[r#"{"error":"io.systemd.CryptEnroll.PasswordRequired"}"#]],
                "PasswordRequired",
            ),
            (&[&[EIO]], "EIO"),
            (&[&[NOT_AUTHORIZED]], "InteractiveAuthenticationRequired"),
            // The service dies
            (&[&[]], ""),
        ];
        for (replies, message) in REPLIES {
            let (mut connection, _server) = fake_server(replies);
            let error = async_io::block_on(CryptEnroll::make(&mut connection)).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
    }

    #[test]
    fn a_generated_recovery_key_is_returned() {
        let (mut connection, _server) =
            fake_server(&[&[r#"{"parameters":{"recoveryKey":"dehg-gntv"}}"#]]);
        let key = async_io::block_on(CryptEnroll::make(&mut connection)).unwrap();
        assert_eq!(key, "dehg-gntv");
    }

    #[test]
    fn enrolling_wipes_the_empty_password() {
        const REPLIES: [&[&[&str]]; 2] = [
            &[&[TPM2_SLOT, PASSWORD_SLOT, "{}"], &[ENROLLED]],
            &[
                &[TPM2_SLOT, r#"{"parameters":{"slot":1,"type":"password"}}"#],
                &[ENROLLED],
            ],
        ];
        for replies in REPLIES {
            let (error, calls) = enroll(replies);
            assert_eq!(error, None);
            assert_eq!(calls.len(), 2);
            assert!(calls[1].contains(r#""wipeSlots":[1]"#), "{}", calls[1]);
            assert!(
                calls[1].contains(r#""recoveryKey":"dehg-gntv""#),
                "{}",
                calls[1]
            );
        }
    }

    #[test]
    fn a_failed_enrollment_is_reported() {
        const REPLIES: [&[&[&str]]; 4] = [
            &[&[PASSWORD_SLOT, "{}"], &[FOREIGN]],
            &[&[PASSWORD_SLOT, "{}"], &[EIO]],
            &[&[PASSWORD_SLOT, "{}"], &[NOT_AUTHORIZED]],
            // The service dies
            &[&[PASSWORD_SLOT, "{}"], &[]],
        ];
        for replies in REPLIES {
            let (error, _) = enroll(replies);
            assert!(error.is_some(), "{replies:?}");
        }
    }

    /// Enrolling without the slots to wipe would leave the empty password on the disk.
    #[test]
    fn nothing_is_enrolled_without_the_slot_of_the_empty_password() {
        const REPLIES: [&[&[&str]]; 6] = [
            &[&[FOREIGN], &[ENROLLED]],
            &[&[EIO], &[ENROLLED]],
            &[&[NOT_AUTHORIZED], &[ENROLLED]],
            // Only some of the slots are known
            &[&[PASSWORD_SLOT, EIO], &[ENROLLED]],
            // There is no password
            &[&[TPM2_SLOT, "{}"], &[ENROLLED]],
            // The service dies
            &[&[PASSWORD_SLOT]],
        ];
        for replies in REPLIES {
            let (error, calls) = enroll(replies);
            assert!(error.is_some(), "{replies:?}");
            assert_eq!(calls.len(), 1, "{replies:?}");
        }
    }
}
