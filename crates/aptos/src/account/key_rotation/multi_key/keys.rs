// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The MultiKey that `aptos account rotate-key` rotates an account to.

use crate::common::types::{CliError, CliTypedResult};
use aptos_cli_common::{multi_key, AccountPrivateKey, AccountPublicKey, ProfileAuthentication};
use aptos_types::transaction::authenticator::MultiKey;
use std::path::PathBuf;

/// The MultiKey to rotate to, and the private keys of it that the CLI holds.
pub(super) struct NewMultiKey {
    public_keys: Vec<AccountPublicKey>,
    threshold: u8,
    /// The private keys that the CLI holds, each with the index of its public key, in
    /// ascending order of index.
    held: Vec<(u8, AccountPrivateKey)>,
}

impl NewMultiKey {
    /// The MultiKey of `public_keys`, in their order, of which `threshold` sign, with the
    /// private keys `held`, each with the file it came from. Returns an error for a threshold
    /// of 0 or above the number of keys, more keys than a MultiKey can have, a public key listed
    /// twice, or a private key that is given twice or whose public key is not listed.
    pub(super) fn new(
        public_keys: Vec<AccountPublicKey>,
        threshold: u8,
        held: Vec<(PathBuf, AccountPrivateKey)>,
    ) -> CliTypedResult<Self> {
        multi_key(&public_keys, threshold)?;
        check_distinct(&public_keys)?;
        let held = bind_held_keys(&public_keys, held)?;
        Ok(Self {
            public_keys,
            threshold,
            held,
        })
    }

    pub(super) fn public_keys(&self) -> &[AccountPublicKey] {
        &self.public_keys
    }

    pub(super) fn multi_key(&self) -> MultiKey {
        multi_key(&self.public_keys, self.threshold).expect("`NewMultiKey::new` checked it")
    }

    /// The account's `multi_key` authentication as a profile holds it.
    pub(super) fn authentication(&self) -> ProfileAuthentication {
        ProfileAuthentication::MultiKey {
            public_keys: self.public_keys.clone(),
            threshold: self.threshold,
        }
    }

    /// The private keys that the CLI holds, each with the index of its public key, in
    /// ascending order of index.
    pub(super) fn into_held(self) -> Vec<(u8, AccountPrivateKey)> {
        self.held
    }
}

/// Returns an error if a public key is listed twice, which would let its holder sign twice.
fn check_distinct(public_keys: &[AccountPublicKey]) -> CliTypedResult<()> {
    for (index, key) in public_keys.iter().enumerate() {
        if let Some(earlier) = public_keys[..index].iter().position(|other| other == key) {
            return Err(CliError::CommandArgumentError(format!(
                "`--new-public-key` gives the same key at indices {} and {}, which would let \
                 its holder sign twice",
                earlier, index
            )));
        }
    }
    Ok(())
}

/// Each private key of `held` with the index of its public key in `public_keys`, in ascending
/// order of index.
fn bind_held_keys(
    public_keys: &[AccountPublicKey],
    held: Vec<(PathBuf, AccountPrivateKey)>,
) -> CliTypedResult<Vec<(u8, AccountPrivateKey)>> {
    let mut bound: Vec<(u8, AccountPrivateKey)> = Vec::new();
    for (file, private_key) in held {
        let error = |problem: &str| {
            CliError::CommandArgumentError(format!(
                "The private key in {} {}",
                file.display(),
                problem
            ))
        };
        let public_key = private_key.public_key();
        let index = public_keys
            .iter()
            .position(|key| *key == public_key)
            .ok_or_else(|| error("is not one of the `--new-public-key` keys"))?;
        let index = u8::try_from(index).expect("A MultiKey has at most 32 keys");
        if bound.iter().any(|(other, _)| *other == index) {
            return Err(error("is given twice"));
        }
        bound.push((index, private_key));
    }
    bound.sort_by_key(|(index, _)| *index);
    Ok(bound)
}
