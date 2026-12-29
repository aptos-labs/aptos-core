// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! `aptos account rotate-key` to a MultiKey of `--new-public-key`, `--new-threshold` and
//! `--new-private-key-file`.

mod keys;
mod profile;
#[cfg(test)]
mod tests;

use self::keys::NewMultiKey;
pub(crate) use self::profile::check_signs_for_account;
use super::{
    check_network_accepts_new_key, check_orderless_rotation_finds_account, check_rotated_to,
    rotation_to_multi_key, submit_rotation, summary_message, RotateKey, RotateSummary,
};
use crate::common::{
    types::{CliError, CliTypedResult},
    utils::prompt_yes_with_override,
};
use aptos_cli_common::{read_from_file, AccountPrivateKey, AccountPublicKey, ProfileConfig};
use aptos_types::{
    account_address::AccountAddress,
    transaction::authenticator::{AuthenticationKey, MultiKey},
};
use std::mem::discriminant;

impl RotateKey {
    /// Rotates the account to the new MultiKey, signed by the current profile's keys, and saves
    /// the profile that signs for the account, if asked.
    pub(super) async fn rotate_to_multi_key(self) -> CliTypedResult<RotateSummary> {
        let (current_key, address) = self.current_key()?;
        let new_key = self.new_multi_key()?;
        for key in one_key_of_each_type(new_key.public_keys()) {
            check_network_accepts_new_key(&self.txn_options, key).await?;
        }
        let multi_key = new_key.multi_key();
        let profile = self.new_multi_key_profile(new_key, address)?;
        let held = profile.signers.len();
        if held >= usize::from(multi_key.signatures_required()) {
            check_signs_for_account(&profile, address, &multi_key)?;
        } else {
            self.confirm_unchecked_keys(&multi_key, held, address)?;
        }
        check_orderless_rotation_finds_account(&self.txn_options, address).await?;
        if current_key.is_some_and(|key| key.derivation_path.is_some()) {
            eprintln!("Approve transaction on your Ledger device");
        }
        let payload = rotation_to_multi_key(&multi_key);
        let transaction = submit_rotation(&self.txn_options, payload).await?;
        let saved_profile = self
            .save_multi_key_profile_if_asked(profile, &multi_key, address)
            .await?;
        Ok(RotateSummary {
            transaction,
            message: summary_message(saved_profile, false, address),
        })
    }

    /// The MultiKey of `--new-public-key` and `--new-threshold`, with the private keys of
    /// `--new-private-key-file`.
    fn new_multi_key(&self) -> CliTypedResult<NewMultiKey> {
        let options = &self.new_auth_key_options;
        let threshold = options.new_threshold.ok_or_else(|| {
            CliError::CommandArgumentError("`--new-public-key` needs `--new-threshold`".to_string())
        })?;
        let encoding = self.txn_options.encoding_options.encoding;
        let held = options
            .new_private_key_file
            .iter()
            .map(|file| {
                let key = read_from_file(file)?;
                let key = AccountPrivateKey::decode(encoding, "--new-private-key-file", key)?;
                Ok((file.clone(), key))
            })
            .collect::<CliTypedResult<Vec<_>>>()?;
        NewMultiKey::new(options.new_public_keys.clone(), threshold, held)
    }

    /// Before a rotation to `multi_key`, of which the CLI holds `held` private keys, fewer than
    /// the signatures that each transaction needs, warns that the CLI can neither check that the
    /// new keys sign for the account nor sign for it, and asks whether to go on.
    fn confirm_unchecked_keys(
        &self,
        multi_key: &MultiKey,
        held: usize,
        address: AccountAddress,
    ) -> CliTypedResult<()> {
        let (threshold, keys) = (multi_key.signatures_required(), multi_key.len());
        eprintln!(
            "WARNING: After this rotation, every transaction of account {address} needs \
             signatures from {threshold} of the {keys} new keys, but the CLI holds only {held} of \
             their private keys. It cannot check that the new keys sign for the account, and the \
             account will need signatures that the CLI cannot produce itself. The new keys do \
             not sign the rotation, so if they are wrong or their holders do not sign, the \
             account is lost."
        );
        prompt_yes_with_override(
            &format!(
                "Do you still want to rotate account {address} to the {threshold}-of-{keys} \
                 MultiKey?"
            ),
            self.txn_options.prompt_options,
        )
    }

    /// Unless `--skip-saving-profile` is given, checks that the account's authentication key
    /// is now the one of `multi_key`, saves `profile` as the profile named by
    /// `--save-to-profile`, and says so.
    async fn save_multi_key_profile_if_asked(
        &self,
        profile: ProfileConfig,
        multi_key: &MultiKey,
        address: AccountAddress,
    ) -> CliTypedResult<Option<String>> {
        if self.new_profile_options.skip_saving_profile {
            return Ok(None);
        }
        let expected = AuthenticationKey::multi_key(multi_key.clone());
        check_rotated_to(&self.txn_options, address, &expected).await?;
        self.insert_new_profile(profile).map(Some)
    }
}

/// The first key of each key type among `keys`, to check that the network accepts that type.
fn one_key_of_each_type(keys: &[AccountPublicKey]) -> Vec<&AccountPublicKey> {
    let mut firsts: Vec<&AccountPublicKey> = Vec::new();
    for key in keys {
        if !firsts
            .iter()
            .any(|first| discriminant(*first) == discriminant(key))
        {
            firsts.push(key);
        }
    }
    firsts
}
