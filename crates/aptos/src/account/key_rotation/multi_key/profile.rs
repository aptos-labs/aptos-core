// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The profile that signs for an account once it is rotated to a MultiKey.

use super::{
    super::{rotation_to_multi_key, RotateKey},
    keys::NewMultiKey,
};
use crate::common::types::{CliError, CliTypedResult};
use aptos_cli_common::{ProfileConfig, ProfileSigner, ProfileSignerSource};
use aptos_move_cli::local_account;
use aptos_types::{
    account_address::AccountAddress,
    chain_id::ChainId,
    transaction::{
        authenticator::{AuthenticationKey, MultiKey},
        RawTransaction,
    },
};

impl NewMultiKey {
    /// The key fields of a profile that signs for the account at `address` once it is rotated
    /// to this MultiKey: its `account`, its `multi_key` `authentication`, and a `local_key`
    /// signer for each private key that the CLI holds. It has no legacy `private_key` or
    /// `public_key`: no single key signs for a MultiKey account, and `validate` refuses a legacy
    /// key that a signer also holds.
    pub(super) fn into_profile(self, address: AccountAddress) -> CliTypedResult<ProfileConfig> {
        let authentication = Some(self.authentication());
        let signers = self
            .into_held()
            .into_iter()
            .map(|(public_key_index, private_key)| ProfileSigner {
                public_key_index,
                source: ProfileSignerSource::LocalKey { private_key },
            })
            .collect();
        let profile = ProfileConfig {
            network: None,
            private_key: None,
            authentication,
            signers,
            public_key: None,
            account: Some(address),
            rest_url: None,
            faucet_url: None,
            derivation_path: None,
        };
        profile.validate()?;
        Ok(profile)
    }
}

impl RotateKey {
    /// The profile that signs for the account at `address` once it is rotated to `new_key`. A
    /// profile to save keeps the network and URLs of the current profile, as the profile for a
    /// single new key does.
    pub(super) fn new_multi_key_profile(
        &self,
        new_key: NewMultiKey,
        address: AccountAddress,
    ) -> CliTypedResult<ProfileConfig> {
        let mut profile = new_key.into_profile(address)?;
        if self.new_profile_options.skip_saving_profile {
            return Ok(profile);
        }
        let current = self.txn_options.profile_options.profile()?;
        profile.network = current.network;
        profile.faucet_url = current.faucet_url;
        profile.rest_url = match self.txn_options.rest_options.url.clone() {
            Some(url) => Some(url.into()),
            None => current.rest_url,
        };
        Ok(profile)
    }
}

/// Checks that `profile`, once saved and loaded again, signs with `multi_key` for the account
/// at `address`, by signing a transaction that no network accepts.
/// `account::rotate_authentication_key_from_public_key` takes the new keys without a signature
/// from them, so a profile that cannot sign would lose the account.
pub(crate) fn check_signs_for_account(
    profile: &ProfileConfig,
    address: AccountAddress,
    multi_key: &MultiKey,
) -> CliTypedResult<()> {
    let yaml =
        serde_yaml::to_string(profile).map_err(|err| CliError::UnexpectedError(err.to_string()))?;
    let saved: ProfileConfig =
        serde_yaml::from_str(&yaml).map_err(|err| CliError::UnexpectedError(err.to_string()))?;
    let payload = rotation_to_multi_key(multi_key);
    let expired = RawTransaction::new(address, 0, payload, 0, 0, 0, ChainId::test());
    let saved_address = saved.account;
    let signed =
        local_account(address, saved.into_sender_private_key()?, 0)?.sign_transaction(expired);
    let signs_for = signed.authenticator_ref().sender().authentication_key();
    if saved_address == Some(address)
        && signed.verify_signature().is_ok()
        && signs_for == Some(AuthenticationKey::multi_key(multi_key.clone()))
    {
        return Ok(());
    }
    Err(CliError::UnexpectedError(format!(
        "The profile would not sign for account {} once rotated, so the account was not rotated",
        address
    )))
}
