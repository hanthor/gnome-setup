/* SPDX-License-Identifier: GPL-3.0-or-later */

mod systemd_crypt_enroll;

use anyhow::{anyhow, ensure};
use log::{error, info};
use zlink::futures_util::StreamExt;

use systemd_crypt_enroll::{CryptEnroll as CryptEnrollTrait, EnrollMechanism};

const SOCKET_PATH: &str = "/run/systemd/io.systemd.CryptEnroll";

#[derive(Debug)]
pub struct CryptEnroll {}

impl CryptEnroll {
    pub fn new() -> Self {
        Self {}
    }

    pub async fn make_recovery_key(&self) -> zlink::Result<String> {
        // TODO: Would be nice to have a demo implementation for the crytpenroll interface
        if crate::is_demo() {
            return Ok(
                "dehgheth-gntevib-lnlijjfc-neerulnn-nndflbbi-bdlhgvg-unvfldlv-lcrcfnbg".to_string(),
            );
        }

        let mut connection = zlink::unix::connect(SOCKET_PATH).await?;
        let result = connection.make_recovery_key().await?.unwrap();

        Ok(result.recovery_key.to_string())
    }

    pub async fn enroll_recovery_key(
        &self,
        node: &str,
        recovery_key: Option<&str>,
    ) -> zlink::Result<Option<String>> {
        // TODO: Would be nice to have a demo implementation for the crytpenroll interface
        if crate::is_demo() {
            info!("Not enrolling a recovery key since setup is run in demo mode");
            return Ok(Some(
                "dehgheth-gntevib-lnlijjfc-neerulnn-nndflbbi-bdlhgvg-unvfldlv-lcrcfnbg".to_string(),
            ));
        }

        let mut connection = zlink::unix::connect(SOCKET_PATH).await?;

        let mut stream = connection.list_slots(node).await?;
        let mut wipe_slots = Vec::with_capacity(1);
        while let Some(result) = stream.next().await {
            let reply = match result {
                Ok(Ok(reply)) => reply,
                Ok(Err(error)) => {
                    error!("Unexpected response while fetching key slots:  {error:?}");
                    continue;
                }
                Err(error) => {
                    error!("Connection to CryptEnroll failed: {error:?}");
                    continue;
                }
            };
            // TODO: Use empty slot once https://github.com/systemd/systemd/pull/42645 is merged
            if reply.r#type == Some(EnrollMechanism::Password) {
                if let Some(slot) = reply.slot {
                    wipe_slots.push(slot)
                }
            }
        }

        drop(stream);

        let result = connection
            .enroll(
                node,                       // node
                &EnrollMechanism::Recovery, // mechanism
                recovery_key,               // recovery_key
                // We enroll an empty password via SysInstall
                Some(""),                  // unlock_password
                Some(wipe_slots.as_ref()), // wipe_slots
            )
            .await?;

        match result {
            Ok(result) => Ok(result.recovery_key.map(|key| key.to_string())),
            Err(error) => {
                error!("Failed to enroll the recovery key: {error}");
                Ok(None)
            }
        }
    }

    /// Make sure `node` doesn't unlock with the empty password SysInstall enrolls.
    ///
    /// CryptEnroll only wipes key slots while enrolling something else, so this leaves a
    /// recovery key behind that nobody knows.
    pub async fn remove_empty_password(&self, node: &str) -> anyhow::Result<()> {
        let mut connection = zlink::unix::connect(SOCKET_PATH).await?;
        Self::replace_empty_password(&mut connection, node).await
    }

    async fn replace_empty_password(
        connection: &mut zlink::unix::Connection,
        node: &str,
    ) -> anyhow::Result<()> {
        let slots = Self::password_slots(connection, node).await?;
        if slots.is_empty() {
            return Ok(());
        }

        let recovery_key = connection
            .make_recovery_key()
            .await?
            .map_err(|error| anyhow!("MakeRecoveryKey failed: {error:?}"))?
            .recovery_key
            .to_string();

        let result = connection
            .enroll(
                node,                       // node
                &EnrollMechanism::Recovery, // mechanism
                Some(&recovery_key),        // recovery_key
                Some(""),                   // unlock_password
                Some(&slots),               // wipe_slots
            )
            .await?;
        match result {
            Ok(_) => {}
            // The empty password already doesn't unlock it
            Err(error) if error.error == "io.systemd.CryptEnroll.PasswordIncorrect" => {
                return Ok(());
            }
            Err(error) => return Err(anyhow!("Enroll failed: {error}")),
        }

        let left = Self::password_slots(connection, node).await?;
        ensure!(left.is_empty(), "Password slots {left:?} were not wiped");

        Ok(())
    }

    async fn password_slots(
        connection: &mut zlink::unix::Connection,
        node: &str,
    ) -> anyhow::Result<Vec<i64>> {
        let mut stream = connection.list_slots(node).await?;
        let mut slots = Vec::new();
        while let Some(result) = stream.next().await {
            let reply = result?.map_err(|error| anyhow!("ListSlots failed: {error}"))?;
            if reply.r#type == Some(EnrollMechanism::Password) {
                slots.extend(reply.slot);
            }
        }
        Ok(slots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interfaces::fake_server::fake_server;

    const PASSWORD_AND_TPM2: &[&str] = &[
        r#"{"parameters":{"slot":0,"type":"password"},"continues":true}"#,
        r#"{"parameters":{"slot":1,"type":"tpm2"}}"#,
    ];
    const RECOVERY_AND_TPM2: &[&str] = &[
        r#"{"parameters":{"slot":1,"type":"tpm2"},"continues":true}"#,
        r#"{"parameters":{"slot":2,"type":"recovery"}}"#,
    ];
    const MADE_KEY: &[&str] = &[r#"{"parameters":{"recoveryKey":"some-key"}}"#];
    const ENROLLED: &[&str] = &[r#"{"parameters":{"slot":2,"wipedSlots":[0]}}"#];
    const SYSTEM_ERROR: &[&str] =
        &[r#"{"error":"io.systemd.System","parameters":{"errno":5,"errnoName":"EIO"}}"#];

    fn replace(replies: &'static [&'static [&'static str]]) -> (anyhow::Result<()>, Vec<String>) {
        let (mut connection, server) = fake_server(replies);
        let result = async_io::block_on(CryptEnroll::replace_empty_password(
            &mut connection,
            "/dev/vda3",
        ));
        drop(connection);
        (result, server.join().unwrap())
    }

    #[test]
    fn the_empty_password_is_wiped() {
        let (result, calls) = replace(&[PASSWORD_AND_TPM2, MADE_KEY, ENROLLED, RECOVERY_AND_TPM2]);
        result.unwrap();

        assert!(
            calls[2].contains(r#""method":"io.systemd.CryptEnroll.Enroll""#),
            "{}",
            calls[2]
        );
        for argument in [
            r#""node":"/dev/vda3""#,
            r#""recoveryKey":"some-key""#,
            r#""unlockPassword":"""#,
            r#""wipeSlots":[0]"#,
        ] {
            assert!(
                calls[2].contains(argument),
                "{argument} is not in {}",
                calls[2]
            );
        }
    }

    #[test]
    fn a_disk_the_empty_password_does_not_unlock_is_left_alone() {
        let (result, calls) = replace(&[RECOVERY_AND_TPM2]);
        result.unwrap();
        assert_eq!(calls.len(), 1);

        let (result, _) = replace(&[
            PASSWORD_AND_TPM2,
            MADE_KEY,
            &[r#"{"error":"io.systemd.CryptEnroll.PasswordIncorrect","parameters":{}}"#],
        ]);
        result.unwrap();
    }

    #[test]
    fn a_remaining_empty_password_is_an_error() {
        const REPLIES: [&[&[&str]]; 3] = [
            &[SYSTEM_ERROR],
            &[PASSWORD_AND_TPM2, MADE_KEY, SYSTEM_ERROR],
            &[PASSWORD_AND_TPM2, MADE_KEY, ENROLLED, PASSWORD_AND_TPM2],
        ];
        for replies in REPLIES {
            assert!(replace(replies).0.is_err(), "{replies:?}");
        }
    }
}
