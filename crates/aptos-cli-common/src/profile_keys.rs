// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! How the keys of a profile bind to its account's authentication.
//!
//! A profile with explicit `authentication` may keep the legacy `private_key` and `public_key`
//! fields, as `aptos account pq-migrate` leaves them, if their key is one of the
//! authentication's public keys and no signer is bound to that key's index. The legacy
//! `private_key` then signs for that index like a `local_key` signer, and an older CLI, which
//! ignores `authentication` and `signers`, still reads the legacy fields.

use crate::{
    AccountPrivateKey, AccountPublicKey, CliError, CliTypedResult, ProfileAuthentication,
    ProfileConfig, ProfileSignerSource,
};

/// The most public keys that an account's authentication can have.
const MAX_PUBLIC_KEYS: usize = 32;

fn invalid(message: &str) -> CliError {
    CliError::CommandArgumentError(message.to_owned())
}

impl ProfileConfig {
    /// Check the scheme and signer bindings, even for partial or watch-only profiles.
    pub fn validate(&self) -> CliTypedResult<()> {
        let Some(auth) = &self.authentication else {
            if !self.signers.is_empty() {
                return Err(invalid("signers require explicit authentication"));
            }
            return Ok(());
        };
        if self.derivation_path.is_some() {
            return Err(invalid(
                "explicit authentication conflicts with a Ledger `derivation_path`",
            ));
        }
        if self.account.is_none() {
            return Err(invalid(
                "explicit authentication requires an account address",
            ));
        }
        let keys = auth.public_keys();
        let threshold = auth.validated_threshold()?;
        if keys.is_empty()
            || keys.len() > MAX_PUBLIC_KEYS
            || threshold == 0
            || usize::from(threshold) > keys.len()
        {
            return Err(invalid("invalid public key count or threshold"));
        }
        let bound = self.validate_signers(keys)?;
        self.validate_legacy_key(auth, &bound)
    }

    /// Checks that each signer is bound to a distinct public key that it can sign for, and
    /// returns which public key indices have a signer.
    fn validate_signers(
        &self,
        keys: &[AccountPublicKey],
    ) -> CliTypedResult<[bool; MAX_PUBLIC_KEYS]> {
        let mut bound = [false; MAX_PUBLIC_KEYS];
        for signer in &self.signers {
            let index = usize::from(signer.public_key_index);
            if index >= keys.len() || bound[index] {
                return Err(invalid("invalid or duplicate signer index"));
            }
            bound[index] = true;
            match &signer.source {
                ProfileSignerSource::LocalKey { private_key } => {
                    if private_key.public_key() != keys[index] {
                        return Err(invalid("signer private key does not match public key"));
                    }
                },
                ProfileSignerSource::Ledger { derivation_path } => {
                    if derivation_path.is_empty()
                        || !matches!(keys[index], AccountPublicKey::Ed25519(_))
                    {
                        return Err(invalid(
                            "Ledger signer requires an Ed25519 public key and derivation path",
                        ));
                    }
                },
            }
        }
        Ok(bound)
    }

    /// Checks that the legacy key fields, if any, agree with each other, and hold one of the
    /// public keys of `auth` that no signer in `bound` is bound to.
    fn validate_legacy_key(
        &self,
        auth: &ProfileAuthentication,
        bound: &[bool; MAX_PUBLIC_KEYS],
    ) -> CliTypedResult<()> {
        if let (Some(private_key), Some(public_key)) = (&self.private_key, &self.public_key) {
            if private_key.public_key() != *public_key {
                return Err(invalid(
                    "legacy `private_key` does not match legacy `public_key`",
                ));
            }
        }
        match legacy_key_index(auth, self.legacy_public_key())? {
            Some(index) if bound[usize::from(index)] => Err(invalid(
                "the legacy key's public key index is also bound in `signers`",
            )),
            Some(_) | None => Ok(()),
        }
    }

    /// The key of the legacy fields: `public_key`, or else the public key of `private_key`.
    pub fn legacy_public_key(&self) -> Option<AccountPublicKey> {
        self.public_key
            .clone()
            .or_else(|| self.private_key.as_ref().map(AccountPrivateKey::public_key))
    }

    /// The private keys that the profile holds for its account, each with the index of its
    /// public key, in ascending order of index: the legacy `private_key`, and the `local_key`
    /// signers. Without explicit `authentication`, the legacy `private_key` has index 0.
    pub fn local_signers(&self) -> CliTypedResult<Vec<(u8, &AccountPrivateKey)>> {
        let legacy = self.legacy_signer_index()?.zip(self.private_key.as_ref());
        let signers = self
            .signers
            .iter()
            .filter_map(|signer| match &signer.source {
                ProfileSignerSource::LocalKey { private_key } => {
                    Some((signer.public_key_index, private_key))
                },
                ProfileSignerSource::Ledger { .. } => None,
            });
        let mut keys: Vec<_> = legacy.into_iter().chain(signers).collect();
        keys.sort_by_key(|(index, _)| *index);
        Ok(keys)
    }

    /// The keys of [`Self::local_signers`], taken out of the profile.
    pub fn into_local_signers(self) -> CliTypedResult<Vec<(u8, AccountPrivateKey)>> {
        let legacy = self.legacy_signer_index()?.zip(self.private_key);
        let signers = self
            .signers
            .into_iter()
            .filter_map(|signer| match signer.source {
                ProfileSignerSource::LocalKey { private_key } => {
                    Some((signer.public_key_index, private_key))
                },
                ProfileSignerSource::Ledger { .. } => None,
            });
        let mut keys: Vec<_> = legacy.into_iter().chain(signers).collect();
        keys.sort_by_key(|(index, _)| *index);
        Ok(keys)
    }

    /// The public key index that the legacy `private_key` signs for.
    fn legacy_signer_index(&self) -> CliTypedResult<Option<u8>> {
        let legacy_key = self.legacy_public_key();
        match &self.authentication {
            None => Ok(legacy_key.map(|_| 0)),
            Some(auth) => legacy_key_index(auth, legacy_key),
        }
    }
}

/// The index of `legacy_key` among the public keys of `auth`, or an error if it is not one
/// of them.
fn legacy_key_index(
    auth: &ProfileAuthentication,
    legacy_key: Option<AccountPublicKey>,
) -> CliTypedResult<Option<u8>> {
    let Some(legacy_key) = legacy_key else {
        return Ok(None);
    };
    let index = auth
        .public_keys()
        .iter()
        .position(|key| *key == legacy_key)
        .ok_or_else(|| {
            invalid("legacy `public_key` is not one of the explicit authentication's public keys")
        })?;
    let index = u8::try_from(index).map_err(|_| invalid("too many public keys"))?;
    Ok(Some(index))
}

impl ProfileAuthentication {
    /// The number of signatures that the account needs, if the key types fit the scheme.
    fn validated_threshold(&self) -> CliTypedResult<u8> {
        match self {
            Self::Ed25519 { public_key } => match public_key {
                AccountPublicKey::Ed25519(_) => Ok(1),
                AccountPublicKey::SlhDsaSha2_128s(_) | AccountPublicKey::MlDsa44(_) => Err(
                    invalid("Ed25519 authentication requires an Ed25519 public key"),
                ),
            },
            Self::SingleKey { .. } => Ok(1),
            Self::MultiEd25519 {
                public_keys,
                threshold,
            } => {
                if public_keys
                    .iter()
                    .any(|key| !matches!(key, AccountPublicKey::Ed25519(_)))
                {
                    return Err(invalid("MultiEd25519 requires Ed25519 public keys"));
                }
                Ok(*threshold)
            },
            Self::MultiKey { threshold, .. } => Ok(*threshold),
        }
    }
}
