// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Crash recovery for a rotation that was asked to save a profile. The journal reserves one
//! operation per source account in a profile store. It contains public metadata only:
//! no signing key, key file, endpoint, signed transaction or bearer token.

use aptos_cli_common::{CliError, CliTypedResult};
use aptos_crypto::HashValue;
use aptos_types::{account_address::AccountAddress, transaction::authenticator::AuthenticationKey};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PendingRotation {
    pub chain_id: u8,
    pub hash: HashValue,
    pub account: AccountAddress,
    pub old_auth_key: AuthenticationKey,
    pub new_auth_key: AuthenticationKey,
    pub expires_at_secs: u64,
    // A retained block identifies this chain even across testnet resets/reused IDs.
    pub checkpoint_version: u64,
    pub checkpoint_block_hash: HashValue,
    pub target_profile: String,
}

pub(super) struct RotationGuard {
    folder: PathBuf,
    account: AccountAddress,
    journal: PathBuf,
    // Never unlink the lock file. Replacing its inode permits two concurrent holders.
    _lock: File,
}

fn io(path: &Path, err: std::io::Error) -> CliError {
    CliError::IO(path.display().to_string(), err)
}

impl RotationGuard {
    pub fn acquire(folder: PathBuf, account: AccountAddress) -> CliTypedResult<Self> {
        let prefix = format!(".rotation-{}", account.to_hex());
        let journal = folder.join(format!("{prefix}.json"));
        let path = folder.join(format!("{prefix}.lock"));
        if let Ok(meta) = fs::symlink_metadata(path.as_path()) {
            if !meta.is_file() {
                return Err(CliError::CommandArgumentError(
                    "rotation lock is not a regular file".into(),
                ));
            }
        }
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = opts.open(&path).map_err(|e| io(path.as_path(), e))?;
        file.try_lock().map_err(|e| {
            CliError::CommandArgumentError(format!(
            "Cannot lock the rotation journal; another rotation/recovery may be in progress: {e}"
        ))
        })?;
        Ok(Self {
            folder,
            account,
            journal,
            _lock: file,
        })
    }

    pub fn read(&self) -> CliTypedResult<Option<PendingRotation>> {
        let path = &self.journal;
        match fs::symlink_metadata(path.as_path()) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io(path.as_path(), e)),
            Ok(meta) if !meta.is_file() => {
                return Err(CliError::CommandArgumentError(
                    "rotation journal is not a regular file".into(),
                ))
            },
            Ok(_) => {},
        }
        let bytes = fs::read(path).map_err(|e| io(path.as_path(), e))?;
        serde_json::from_slice(&bytes).map(Some).map_err(|_| {
            CliError::CommandArgumentError(
                "Invalid rotation journal; refusing to sign or discard it".into(),
            )
        })
    }

    pub fn require_empty(&self) -> CliTypedResult<()> {
        if let Some(record) = self.read()? {
            return Err(CliError::CommandArgumentError(format!(
                "Rotation {} for {} is unresolved. Use `aptos account recover-rotation` before starting another saved rotation; nothing was submitted.",
                record.hash.to_hex_literal(), record.account,
            )));
        }
        Ok(())
    }

    /// Durable before the first submit attempt. Even a post-rename sync failure
    /// must stop submission; the record is recoverable after expiration.
    pub fn begin(&self, record: &PendingRotation) -> CliTypedResult<()> {
        if record.account != self.account {
            return Err(CliError::CommandArgumentError(
                "Rotation account does not match its journal".into(),
            ));
        }
        let path = &self.journal;
        let mut tmp =
            tempfile::NamedTempFile::new_in(&self.folder).map_err(|e| io(path.as_path(), e))?;
        let bytes = serde_json::to_vec(record)
            .map_err(|_| CliError::UnexpectedError("Cannot encode rotation journal".into()))?;
        tmp.write_all(&bytes).map_err(|e| io(path.as_path(), e))?;
        tmp.as_file()
            .sync_all()
            .map_err(|e| io(path.as_path(), e))?;
        tmp.persist_noclobber(path)
            .map_err(|e| io(path.as_path(), e.error))?;
        self.sync_folder()
    }

    pub fn complete(&self, record: &PendingRotation) -> CliTypedResult<()> {
        if self.read()?.as_ref() != Some(record) {
            return Err(CliError::CommandArgumentError(
                "Rotation journal changed; refusing to remove it".into(),
            ));
        }
        let path = &self.journal;
        fs::remove_file(path).map_err(|e| io(path.as_path(), e))?;
        self.sync_folder()
    }

    fn sync_folder(&self) -> CliTypedResult<()> {
        #[cfg(unix)]
        File::open(&self.folder)
            .and_then(|f| f.sync_all())
            .map_err(|e| io(&self.folder, e))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> PendingRotation {
        PendingRotation {
            chain_id: 4,
            hash: HashValue::sha3_256_of(b"public transaction"),
            account: AccountAddress::ONE,
            old_auth_key: AuthenticationKey::new([1; 32]),
            new_auth_key: AuthenticationKey::new([2; 32]),
            expires_at_secs: 1234567,
            checkpoint_version: 42,
            checkpoint_block_hash: HashValue::sha3_256_of(b"public block"),
            target_profile: "new-key".into(),
        }
    }

    #[test]
    fn restart_retains_record_without_signing_material_and_prevents_another_send() {
        let dir = tempfile::tempdir().unwrap();
        let pending = record();
        {
            let first = RotationGuard::acquire(dir.path().to_owned(), AccountAddress::ONE).unwrap();
            first.require_empty().unwrap();
            first.begin(&pending).unwrap();
            assert!(RotationGuard::acquire(dir.path().to_owned(), AccountAddress::ONE).is_err());
            assert!(first.begin(&pending).is_err());
            RotationGuard::acquire(dir.path().to_owned(), AccountAddress::TWO)
                .unwrap()
                .require_empty()
                .unwrap();
            let fields: serde_json::Value = serde_json::from_slice(
                &fs::read(
                    dir.path()
                        .join(format!(".rotation-{}.json", AccountAddress::ONE.to_hex())),
                )
                .unwrap(),
            )
            .unwrap();
            let fields = fields.as_object().unwrap();
            assert_eq!(fields.len(), 9);
            assert!(!fields.contains_key("private_key"));
            assert!(!fields.contains_key("signed_transaction"));
        }
        // Simulates a process exiting after sending but before a response/save.
        let restart = RotationGuard::acquire(dir.path().to_owned(), AccountAddress::ONE).unwrap();
        assert!(restart.require_empty().is_err());
        assert_eq!(restart.read().unwrap().as_ref(), Some(&pending));
        let mut different = record();
        different.hash = HashValue::sha3_256_of(b"other transaction");
        assert!(restart.complete(&different).is_err());
        assert!(restart.require_empty().is_err());
        restart.complete(&pending).unwrap();
        restart.require_empty().unwrap();
    }

    #[test]
    fn malformed_journal_is_not_treated_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path()
                .join(format!(".rotation-{}.json", AccountAddress::ONE.to_hex())),
            b"{",
        )
        .unwrap();
        let guard = RotationGuard::acquire(dir.path().to_owned(), AccountAddress::ONE).unwrap();
        assert!(guard.require_empty().is_err());
        assert!(guard.begin(&record()).is_err());
        assert_eq!(
            fs::read(
                dir.path()
                    .join(format!(".rotation-{}.json", AccountAddress::ONE.to_hex()))
            )
            .unwrap(),
            b"{"
        );
    }
}
