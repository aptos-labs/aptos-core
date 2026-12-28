// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

mod import;
mod profile;
#[cfg(test)]
mod tests;

use self::profile::UpgradedProfile;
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
    AccountPublicKey, AccountType, HybridPrivateKey, HybridPublicKey, SenderPrivateKey,
};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey};
use aptos_types::{account_address::AccountAddress, transaction::authenticator::AuthenticationKey};
use async_trait::async_trait;
use clap::Parser;
pub(crate) use import::upgraded_account_key;
use serde::{Deserialize, Serialize};

/// Upgrade an Ed25519 account to a post-quantum account
///
/// Rotates the account's authentication key to a 2-of-2 MultiKey of its
/// Ed25519 key and an SLH-DSA-SHA2-128s key. Every transaction of the
/// account then needs a signature from both keys. That protects the account
/// from a quantum computer that breaks Ed25519, and keeps it as safe as it
/// is today if SLH-DSA-SHA2-128s is broken.
///
/// The SLH-DSA-SHA2-128s key is derived from the Ed25519 private key, as in
/// Petra, and the account keeps its address. `aptos init` with the Ed25519
/// private key sets up a profile that signs for the upgraded account.
///
/// The profile that holds the Ed25519 key is updated to sign with both keys.
/// For an account that was already upgraded, for example in Petra, the
/// command only updates the profile.
#[derive(Debug, Parser)]
pub struct UpgradeToPostQuantum {
    #[clap(flatten)]
    pub(crate) txn_options: TransactionOptions,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct UpgradeSummary {
    message: String,
    /// The rotation, unless the account was already upgraded.
    #[serde(skip_serializing_if = "Option::is_none")]
    transaction: Option<TransactionSummary>,
}

#[async_trait]
impl CliCommand<UpgradeSummary> for UpgradeToPostQuantum {
    fn command_name(&self) -> &'static str {
        "UpgradeToPostQuantum"
    }

    async fn execute(self) -> CliTypedResult<UpgradeSummary> {
        let (ed25519_key, address) = self.ed25519_key_and_address()?;
        let hybrid_key = HybridPrivateKey::derive(&ed25519_key)?;
        let hybrid_public_key = hybrid_key.public_key();
        // Before the rotation, so that it cannot leave a profile that the CLI fails to update.
        let profile = UpgradedProfile::prepare(&self.txn_options, hybrid_key, address)?;
        let transaction = self
            .rotate_unless_upgraded(&ed25519_key, &hybrid_public_key, address)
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
            None => "was already upgraded to a post-quantum account",
        };
        Ok(UpgradeSummary {
            message: format!("Account {} {}. {}", address, state, how_to_sign),
            transaction,
        })
    }
}

impl UpgradeToPostQuantum {
    /// The Ed25519 private key and the address of the account.
    fn ed25519_key_and_address(&self) -> CliTypedResult<(Ed25519PrivateKey, AccountAddress)> {
        match self.txn_options.get_transaction_account_type()? {
            AccountType::Local => {},
            AccountType::HardwareWallet => {
                return Err(CliError::CommandArgumentError(
                    "An account whose Ed25519 key is on a Ledger device cannot be upgraded: \
                     the SLH-DSA-SHA2-128s key is derived from the Ed25519 private key, which \
                     does not leave the device"
                        .to_string(),
                ));
            },
        }
        let (private_key, address) = match self.txn_options.get_sender_key_and_address()? {
            (SenderPrivateKey::Single(key), address) => (key, address),
            (SenderPrivateKey::MultiKey { .. }, address) => {
                return Err(CliError::CommandArgumentError(format!(
                    "The profile already signs for account {} with a MultiKey. To set up a \
                     profile for an upgraded account, run `aptos init` with its Ed25519 \
                     private key",
                    address
                )));
            },
        };
        let key = private_key.try_into_ed25519("Upgrading to a post-quantum account")?;
        Ok((key, address))
    }

    /// Rotates the account to `hybrid_key` and returns the rotation, or returns `None` if the
    /// account was already rotated to it.
    async fn rotate_unless_upgraded(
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
            &format!("Do you want to upgrade account {address} to a post-quantum account?"),
            self.txn_options.prompt_options,
        )?;
        let payload = rotation_to_multi_key(&hybrid_key.multi_key());
        submit_rotation(&self.txn_options, payload).await
    }
}
