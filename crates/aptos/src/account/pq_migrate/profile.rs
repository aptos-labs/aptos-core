// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The profile that `aptos account pq-migrate` updates.

use super::rotation_to_hybrid;
use crate::common::types::{
    CliConfig, CliError, CliTypedResult, ConfigSearchMode, TransactionOptions, DEFAULT_PROFILE,
};
use aptos_cli_common::{
    AccountPrivateKey, GlobalConfig, HybridPublicKey, ProfileAuthentication, ProfileConfig,
    SenderPrivateKey,
};
use aptos_crypto::ed25519::Ed25519PrivateKey;
use aptos_types::{
    account_address::AccountAddress, chain_id::ChainId, transaction::RawTransaction,
};

/// The profile that signs for the migrated account.
pub(super) enum MigratedProfile {
    /// Profile `name` of `config`, with `authentication: hybrid`, which `save` saves if that
    /// changed it.
    Profile {
        name: String,
        config: CliConfig,
        changed: bool,
    },
    /// The key came from `--private-key` or `--private-key-file`, so no profile is updated.
    None,
}

impl MigratedProfile {
    /// Sets `authentication: hybrid` on the profile that `txn_options` reads `ed25519_key` from,
    /// without saving it yet. Returns an error if the profile, as saved, would not sign with
    /// `public_key` for the account at `address`.
    pub(super) fn prepare(
        txn_options: &TransactionOptions,
        ed25519_key: Ed25519PrivateKey,
        public_key: &HybridPublicKey,
        address: AccountAddress,
    ) -> CliTypedResult<Self> {
        if txn_options.private_key_options.has_key_or_file() {
            // The profile that `aptos init` sets up with the key.
            let private_key = AccountPrivateKey::Ed25519(ed25519_key);
            let mut profile = ProfileConfig {
                public_key: Some(private_key.public_key()),
                private_key: Some(private_key),
                ..ProfileConfig::default()
            };
            add_hybrid_authentication(&mut profile, address);
            check_signs_for_account(&profile, address, public_key)?;
            return Ok(Self::None);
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
        let changed = add_hybrid_authentication(profile, address);
        check_signs_for_account(profile, address, public_key)?;
        Ok(Self::Profile {
            name,
            config,
            changed,
        })
    }

    /// Saves the profile if it changed, and says how the account at `address` now signs.
    pub(super) fn save(self, address: AccountAddress, migrated: bool) -> CliTypedResult<String> {
        let account = if migrated {
            format!("Migrated account {address} to a post-quantum account")
        } else {
            format!("Account {address} is already a post-quantum account")
        };
        match self {
            Self::Profile {
                name,
                config,
                changed: true,
            } => {
                config.save()?;
                Ok(format!(
                    "{account}; profile {name} now signs with both keys."
                ))
            },
            Self::Profile {
                name,
                changed: false,
                ..
            } => Ok(format!(
                "{account}; profile {name} already signs with both keys."
            )),
            Self::None => Ok(format!(
                "{account}. Run `aptos init` with the Ed25519 private key and `--account \
                 {address}` to set up a profile that signs with both keys."
            )),
        }
    }
}

/// Sets `authentication: hybrid` on `profile`, and its `account` if it has none, and returns
/// whether that changed it. Its other fields stay as they are, so older CLIs still read them.
pub(super) fn add_hybrid_authentication(
    profile: &mut ProfileConfig,
    address: AccountAddress,
) -> bool {
    let changed =
        profile.authentication != Some(ProfileAuthentication::HYBRID) || profile.account.is_none();
    profile.authentication = Some(ProfileAuthentication::HYBRID);
    profile.account.get_or_insert(address);
    changed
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

/// Checks that `profile`, once saved and loaded again, signs with `public_key` for the
/// account at `address`, by signing a transaction that no network accepts.
/// `account::rotate_authentication_key_from_public_key` takes the new keys without a signature
/// from them, so a profile that cannot sign would lose the account.
pub(super) fn check_signs_for_account(
    profile: &ProfileConfig,
    address: AccountAddress,
    public_key: &HybridPublicKey,
) -> CliTypedResult<()> {
    let yaml =
        serde_yaml::to_string(profile).map_err(|err| CliError::UnexpectedError(err.to_string()))?;
    let saved: ProfileConfig =
        serde_yaml::from_str(&yaml).map_err(|err| CliError::UnexpectedError(err.to_string()))?;
    let saved_address = saved.account;
    let signed = match saved.into_sender_private_key()? {
        Some(SenderPrivateKey::Hybrid(key)) => {
            let payload = rotation_to_hybrid(public_key);
            let expired = RawTransaction::new(address, 0, payload, 0, 0, 0, ChainId::test());
            Some(key.sign_transaction(expired)?)
        },
        Some(SenderPrivateKey::Single(_)) | None => None,
    };
    let signs_for = signed
        .filter(|txn| txn.verify_signature().is_ok())
        .and_then(|txn| txn.authenticator_ref().sender().authentication_key());
    if saved_address == Some(address) && signs_for == Some(public_key.authentication_key()) {
        return Ok(());
    }
    Err(CliError::UnexpectedError(format!(
        "The profile would not sign for the post-quantum account {address}, so the account was \
         not rotated"
    )))
}
