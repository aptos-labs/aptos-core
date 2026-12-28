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
        check_orderless_rotation_finds_account, rotation_to_multi_key, submit_rotation,
    },
    common::{
        types::{CliCommand, CliError, CliTypedResult, TransactionOptions, TransactionSummary},
        utils::prompt_yes_with_override,
    },
};
use aptos_cli_common::{
    AccountPrivateKey, AccountPublicKey, HybridPrivateKey, HybridPublicKey, ProfileConfig,
};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey};
use aptos_types::{account_address::AccountAddress, transaction::authenticator::AuthenticationKey};
use async_trait::async_trait;
use clap::Parser;
pub(crate) use import::migrated_account_key;
use serde::{Deserialize, Serialize};

/// Migrate an Ed25519 account to a post-quantum account
///
/// Rotates the account's authentication key to a 2-of-2 MultiKey of its
/// Ed25519 key and an SLH-DSA-SHA2-128s key. Every transaction of the
/// account then needs a signature from both keys. That protects the account
/// from a quantum computer that breaks Ed25519, and keeps it as safe as it
/// is today if SLH-DSA-SHA2-128s is broken.
///
/// The SLH-DSA-SHA2-128s key is derived from the Ed25519 private key, as in
/// Petra, and the account keeps its address. `aptos init` with the Ed25519
/// private key sets up a profile that signs for the migrated account.
///
/// The profile that holds the Ed25519 key keeps it as it is, and gets the
/// account's `multi_key` authentication and the SLH-DSA-SHA2-128s key added.
/// For an account that was already migrated, for example in Petra, the
/// command only adds what the profile lacks.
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
        let hybrid_key = HybridPrivateKey::derive(&ed25519_key)?;
        let hybrid_public_key = hybrid_key.public_key();
        // Before the rotation, so that it cannot leave a profile that the CLI fails to update.
        let profile = MigratedProfile::prepare(&self.txn_options, hybrid_key, address)?;
        let transaction = self
            .rotate_unless_migrated(&ed25519_key, &hybrid_public_key, address)
            .await?;
        let how_to_sign = profile.save().map_err(|err| {
            CliError::UnexpectedError(format!(
                "Account {} is a post-quantum account, but the CLI failed to save the profile: \
                 {}. `aptos init` with the Ed25519 private key sets up a profile that signs \
                 for the account",
                address, err
            ))
        })?;
        let state = match transaction {
            Some(_) => "now needs an Ed25519 and an SLH-DSA-SHA2-128s signature",
            None => "was already migrated to a post-quantum account",
        };
        Ok(MigrateSummary {
            message: format!("Account {} {}. {}", address, state, how_to_sign),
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
        let (key, address) = match options
            .private_key_options
            .extract_private_key_cli(encoding)?
        {
            Some(key) => {
                let address = options
                    .sender_account
                    .unwrap_or_else(|| key.public_key().account_address());
                (key, address)
            },
            None => {
                profile_ed25519_key(options.profile_options.profile()?, options.sender_account)?
            },
        };
        let key = key.try_into_ed25519("Migrating to a post-quantum account")?;
        Ok((key, address))
    }

    /// Rotates the account to `hybrid_key` and returns the rotation, or returns `None` if the
    /// account was already rotated to it.
    async fn rotate_unless_migrated(
        &self,
        ed25519_key: &Ed25519PrivateKey,
        hybrid_key: &HybridPublicKey,
        address: AccountAddress,
    ) -> CliTypedResult<Option<TransactionSummary>> {
        let client = self.txn_options.rest_client()?;
        let current_auth_key = account_authentication_key(&client, address).await?;
        let ed25519_auth_key = AuthenticationKey::ed25519(&ed25519_key.public_key());
        if current_auth_key == hybrid_key.authentication_key() {
            return Ok(None);
        }
        if current_auth_key != ed25519_auth_key {
            return Err(CliError::CommandArgumentError(format!(
                "The Ed25519 key does not control account {}: the key's authentication key is \
                 {}, and the account's is {}",
                address, ed25519_auth_key, current_auth_key
            )));
        }
        let summary = self.rotate(hybrid_key, address).await?;
        // Only a profile that the account's authentication key agrees with is saved.
        let new_auth_key = account_authentication_key(&client, address).await?;
        if new_auth_key != hybrid_key.authentication_key() {
            return Err(CliError::UnexpectedError(format!(
                "The rotation succeeded, but account {} has authentication key {} instead of {}, \
                 so the profile was not updated",
                address,
                new_auth_key,
                hybrid_key.authentication_key()
            )));
        }
        Ok(Some(summary))
    }

    async fn rotate(
        &self,
        hybrid_key: &HybridPublicKey,
        address: AccountAddress,
    ) -> CliTypedResult<TransactionSummary> {
        let slh_dsa_key = AccountPublicKey::SlhDsaSha2_128s(hybrid_key.slh_dsa().clone());
        check_network_accepts_new_key(&self.txn_options, &slh_dsa_key).await?;
        check_orderless_rotation_finds_account(&self.txn_options, address).await?;
        eprintln!(
            "Every transaction of account {address} will need an Ed25519 and an \
             SLH-DSA-SHA2-128s signature, and the account keeps its address. The \
             SLH-DSA-SHA2-128s key is derived from the Ed25519 private key, which remains the \
             account's only secret: keep it backed up, since `aptos init` with it sets up a \
             profile that signs for the account. CLI versions and wallets that cannot sign with \
             this 2-of-2 MultiKey can no longer sign for the account."
        );
        prompt_yes_with_override(
            &format!("Do you want to migrate account {address} to a post-quantum account?"),
            self.txn_options.prompt_options,
        )?;
        let payload = rotation_to_multi_key(&hybrid_key.multi_key());
        submit_rotation(&self.txn_options, payload).await
    }
}

/// The key that signs for the first public key of `profile`, from which the
/// SLH-DSA-SHA2-128s key is derived, and the account's address. That is the legacy
/// `private_key` of a profile that was not migrated or was migrated by the CLI.
fn profile_ed25519_key(
    profile: ProfileConfig,
    sender_account: Option<AccountAddress>,
) -> CliTypedResult<(AccountPrivateKey, AccountAddress)> {
    let no_key = || {
        CliError::CommandArgumentError(
            "The profile holds no private key for the account's Ed25519 key, from which the \
             SLH-DSA-SHA2-128s key is derived. An account whose Ed25519 key is on a Ledger \
             device cannot be migrated, since the private key does not leave the device"
                .to_string(),
        )
    };
    if profile.derivation_path.is_some() {
        return Err(no_key());
    }
    let account = sender_account.or(profile.account);
    let (_, key) = profile
        .into_local_signers()?
        .into_iter()
        .find(|(index, _)| *index == 0)
        .ok_or_else(no_key)?;
    let address = account.unwrap_or_else(|| key.public_key().account_address());
    Ok((key, address))
}
