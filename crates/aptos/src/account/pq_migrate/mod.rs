// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod import;
mod profile;
#[cfg(test)]
mod tests;

use self::profile::MigratedProfile;
use crate::{
    account::key_rotation::{
        account_authentication_key, check_network_accepts_new_key,
        check_orderless_rotation_finds_account,
    },
    common::types::{
        CliCommand, CliError, CliTypedResult, ProfileConfig, TransactionOptions,
        TransactionOptionsExt, TransactionSummary,
    },
};
use aptos_cached_packages::aptos_stdlib;
use aptos_cli_common::{AccountPrivateKey, AccountPublicKey, HybridPrivateKey, HybridPublicKey};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey};
use aptos_types::{
    account_address::AccountAddress,
    transaction::{
        authenticator::{AuthenticationKey, Scheme},
        TransactionPayload,
    },
};
use async_trait::async_trait;
use clap::Parser;
pub(crate) use import::migrated_account;
use serde::{Deserialize, Serialize};

/// Migrate an Ed25519 account to a post-quantum account
///
/// Rotates the account's authentication key so that every transaction of the
/// account needs a signature from both its Ed25519 key and an
/// SLH-DSA-SHA2-128s key. That protects the account from a quantum computer
/// that breaks Ed25519, and keeps it as safe as it is today if
/// SLH-DSA-SHA2-128s is broken. The account keeps its address.
///
/// The SLH-DSA-SHA2-128s key is derived from the Ed25519 private key, which
/// remains the account's only secret. The profile keeps the Ed25519 key and
/// gets `authentication: hybrid`. `aptos init` with the Ed25519 private key
/// sets up a profile for the migrated account.
///
/// CLI versions and wallets without hybrid-account support can no longer
/// sign for the account.
#[derive(Debug, Parser)]
pub struct PqMigrate {
    #[clap(flatten)]
    pub(crate) txn_options: TransactionOptions,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct MigrateSummary {
    message: String,
    /// The rotation, unless the account was already migrated.
    #[serde(skip_serializing_if = "Option::is_none")]
    transaction: Option<TransactionSummary>,
}

#[async_trait]
impl CliCommand<MigrateSummary> for PqMigrate {
    fn command_name(&self) -> &'static str {
        "PqMigrate"
    }

    async fn execute(self) -> CliTypedResult<MigrateSummary> {
        let (ed25519_key, address) = self.ed25519_key_and_address()?;
        let public_key = HybridPrivateKey::derive(&ed25519_key)?.public_key();
        let ed25519_auth_key = AuthenticationKey::ed25519(&ed25519_key.public_key());
        // Before the rotation, so that it cannot leave a profile that the CLI fails to update.
        let profile =
            MigratedProfile::prepare(&self.txn_options, ed25519_key, &public_key, address)?;
        let transaction = self
            .rotate_unless_migrated(ed25519_auth_key, &public_key, address)
            .await?;
        let message = profile
            .save(address, transaction.is_some())
            .map_err(|err| {
                CliError::UnexpectedError(format!(
                    "Account {address} is a post-quantum account, but the CLI failed to save \
                     the profile: {err}. `aptos init` with the Ed25519 private key sets up a \
                     profile that signs for the account"
                ))
            })?;
        Ok(MigrateSummary {
            message,
            transaction,
        })
    }
}

impl PqMigrate {
    /// The Ed25519 private key and the address of the account, from `--private-key` or
    /// `--private-key-file`, or else from the profile.
    fn ed25519_key_and_address(&self) -> CliTypedResult<(Ed25519PrivateKey, AccountAddress)> {
        let options = &self.txn_options;
        let encoding = options.encoding_options.encoding;
        let (key, account) = match options
            .private_key_options
            .extract_private_key_cli(encoding)?
        {
            Some(key) => (key, None),
            None => profile_ed25519_key(options.profile_options.profile()?)?,
        };
        let address = options
            .sender_account
            .or(account)
            .unwrap_or_else(|| key.public_key().account_address());
        let key = key.try_into_ed25519("Migrating to a post-quantum account")?;
        Ok((key, address))
    }

    /// Rotates the account to `public_key` and returns the rotation, or returns `None` if the
    /// account was already rotated to it.
    async fn rotate_unless_migrated(
        &self,
        ed25519_auth_key: AuthenticationKey,
        public_key: &HybridPublicKey,
        address: AccountAddress,
    ) -> CliTypedResult<Option<TransactionSummary>> {
        let client = self.txn_options.rest_client()?;
        let current_auth_key = account_authentication_key(&client, address).await?;
        let hybrid_auth_key = public_key.authentication_key();
        if current_auth_key == hybrid_auth_key {
            return Ok(None);
        }
        if current_auth_key != ed25519_auth_key {
            return Err(CliError::CommandArgumentError(format!(
                "The Ed25519 key does not control account {address}: the key's authentication \
                 key is {ed25519_auth_key}, and the account's is {current_auth_key}"
            )));
        }
        let summary = self.rotate(public_key, address).await?;
        // Only a profile that the account's authentication key agrees with is saved.
        let new_auth_key = account_authentication_key(&client, address).await?;
        if new_auth_key != hybrid_auth_key {
            return Err(CliError::UnexpectedError(format!(
                "The rotation succeeded, but account {address} has authentication key \
                 {new_auth_key} instead of {hybrid_auth_key}, so the profile was not updated"
            )));
        }
        Ok(Some(summary))
    }

    /// Submits the rotation to `public_key`, after the one prompt that asks to confirm it.
    async fn rotate(
        &self,
        public_key: &HybridPublicKey,
        address: AccountAddress,
    ) -> CliTypedResult<TransactionSummary> {
        let slh_dsa_key = AccountPublicKey::SlhDsaSha2_128s(public_key.slh_dsa().clone());
        check_network_accepts_new_key(&self.txn_options, &slh_dsa_key).await?;
        check_orderless_rotation_finds_account(&self.txn_options, address).await?;
        let purpose = format!("to migrate account {address} to a post-quantum account");
        let payload = rotation_to_hybrid(public_key);
        let summary = self
            .txn_options
            .submit_transaction_with_purpose(payload, Some(&purpose))
            .await
            .map(TransactionSummary::from)?;
        match summary.success {
            Some(true) => Ok(summary),
            Some(false) => Err(CliError::ApiError(format!(
                "Transaction {} was not executed successfully: {}",
                summary.transaction_hash,
                summary.vm_status.unwrap_or_default()
            ))),
            None => Err(CliError::UnexpectedError(
                "Malformed transaction response".to_string(),
            )),
        }
    }
}

/// The local Ed25519 private key of `profile`, from which the SLH-DSA-SHA2-128s key is
/// derived, and the profile's account.
fn profile_ed25519_key(
    profile: ProfileConfig,
) -> CliTypedResult<(AccountPrivateKey, Option<AccountAddress>)> {
    let no_key = || {
        CliError::CommandArgumentError(
            "The profile has no `private_key`, from which the SLH-DSA-SHA2-128s key is \
             derived. An account whose key is on a Ledger device cannot be migrated, since the \
             private key does not leave the device"
                .to_string(),
        )
    };
    if profile.derivation_path.is_some() {
        return Err(no_key());
    }
    let key = profile.private_key.ok_or_else(no_key)?;
    Ok((key, profile.account))
}

/// The `account::rotate_authentication_key_from_public_key` payload that rotates to the keys of
/// a post-quantum account. Move checks neither the order of the keys nor the number of
/// signatures required, both of which the authentication key depends on.
fn rotation_to_hybrid(public_key: &HybridPublicKey) -> TransactionPayload {
    aptos_stdlib::account_rotate_authentication_key_from_public_key(
        Scheme::MultiKey as u8,
        public_key.multi_key().to_bytes(),
    )
}
