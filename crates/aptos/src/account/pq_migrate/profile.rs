// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The profile that `aptos account pq-migrate` updates.

use crate::{
    account::key_rotation::check_signs_for_account,
    common::types::{
        CliConfig, CliError, CliTypedResult, ConfigSearchMode, TransactionOptions, DEFAULT_PROFILE,
    },
};
use aptos_cli_common::{GlobalConfig, HybridPrivateKey, ProfileConfig};
use aptos_types::account_address::AccountAddress;

/// The profile that signs for the migrated account.
pub(super) enum MigratedProfile {
    /// Profile `name` of `config`, with the fields added that it needs to sign with both keys,
    /// which `save` saves if any were added.
    Profile {
        name: String,
        config: CliConfig,
        changed: bool,
    },
    /// The key came from `--private-key` or `--private-key-file`, so no profile is updated.
    None { address: AccountAddress },
}

impl MigratedProfile {
    /// Adds to the profile that `txn_options` reads the key from what it needs to sign with
    /// `key` for the account at `address`, without saving it yet. Returns an error if the
    /// profile, as saved, would not sign for the account.
    pub(super) fn prepare(
        txn_options: &TransactionOptions,
        key: HybridPrivateKey,
        address: AccountAddress,
    ) -> CliTypedResult<Self> {
        let public_key = key.public_key();
        if txn_options.private_key_options.has_key_or_file() {
            let mut profile = ProfileConfig::default();
            profile.add_hybrid_key(key, address)?;
            check_signs_for_account(&profile, address, &public_key.multi_key())?;
            return Ok(Self::None { address });
        }
        check_saved_where_read()?;
        let name = txn_options
            .profile_options
            .profile_name()
            .unwrap_or(DEFAULT_PROFILE)
            .to_string();
        let mut config = CliConfig::load(ConfigSearchMode::CurrentDirAndParents)?;
        let profile = config
            .profiles
            .as_mut()
            .and_then(|profiles| profiles.get_mut(&name))
            .ok_or_else(|| CliError::ConfigNotFoundError(name.clone()))?;
        let before = yaml_value(profile)?;
        profile.add_hybrid_key(key, address)?;
        let changed = yaml_value(profile)? != before;
        check_signs_for_account(profile, address, &public_key.multi_key())?;
        Ok(Self::Profile {
            name,
            config,
            changed,
        })
    }

    /// Saves the profile, and returns how to sign for the account.
    pub(super) fn save(self) -> CliTypedResult<String> {
        match self {
            Self::Profile {
                name,
                changed: false,
                ..
            } => Ok(format!("Profile {} already signs with both keys", name)),
            Self::Profile {
                name,
                config,
                changed: true,
            } => {
                config.save()?;
                Ok(format!(
                    "Added the account's `multi_key` authentication and SLH-DSA-SHA2-128s key \
                     to profile {}, which keeps its Ed25519 key and signs with both keys",
                    name
                ))
            },
            Self::None { address } => Ok(format!(
                "To set up a profile that signs for it, run `aptos init` with the Ed25519 \
                 private key and `--account {}`",
                address
            )),
        }
    }
}

fn yaml_value(profile: &ProfileConfig) -> CliTypedResult<serde_yaml::Value> {
    serde_yaml::to_value(profile).map_err(|err| CliError::UnexpectedError(err.to_string()))
}

/// Returns an error where the CLI would not save the profile to the file it read the profile
/// from, which would leave that profile unable to sign for the account. The CLI reads
/// `.aptos/config.yaml` from the current directory or a parent, and saves it to the current
/// directory.
fn check_saved_where_read() -> CliTypedResult<()> {
    let global_config = GlobalConfig::load()?;
    let read_from = global_config.get_config_location(ConfigSearchMode::CurrentDirAndParents)?;
    let saved_to = global_config.get_config_location(ConfigSearchMode::CurrentDir)?;
    if read_from == saved_to {
        return Ok(());
    }
    Err(CliError::CommandArgumentError(format!(
        "The profile is in {}, but from this directory the CLI would save it to {}. Run the \
         command from the directory that holds {}",
        read_from.display(),
        saved_to.display(),
        read_from.display()
    )))
}
