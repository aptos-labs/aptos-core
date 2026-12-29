// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The keys that a profile signs with, as its `authentication` says.

use super::{
    AccountPrivateKey, AccountPublicKey, HybridPrivateKey, SenderPrivateKey, SenderPublicKey,
};
use crate::{CliError, CliTypedResult, ProfileConfig};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey};
use serde::{Deserialize, Serialize};

/// How the account of a profile signs, if not with the profile's `private_key`
/// alone. An older CLI ignores it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProfileAuthentication {
    /// A hybrid account: the Ed25519 `private_key` and the SLH-DSA-SHA2-128s
    /// key derived from it both sign.
    Hybrid { derivation_scheme: DerivationScheme },
}

/// How the SLH-DSA-SHA2-128s key of a hybrid account is derived from its
/// Ed25519 private key.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum DerivationScheme {
    /// HKDF-SHA512 of the Ed25519 private key, as Petra derives it.
    #[serde(rename = "ed25519-hkdf-sha512-v1")]
    Ed25519HkdfSha512V1,
}

impl ProfileAuthentication {
    /// The authentication of a hybrid account whose key is derived as Petra derives it.
    pub const HYBRID: Self = Self::Hybrid {
        derivation_scheme: DerivationScheme::Ed25519HkdfSha512V1,
    };
}

impl ProfileConfig {
    /// Returns an error if the profile cannot sign as its `authentication` says.
    pub fn validate(&self) -> CliTypedResult<()> {
        self.hybrid_ed25519_key().map(|_| ())
    }

    /// The keys of the profile's hybrid account, if it has `authentication: hybrid`.
    pub fn hybrid_private_key(&self) -> CliTypedResult<Option<HybridPrivateKey>> {
        self.hybrid_ed25519_key()?
            .map(HybridPrivateKey::derive)
            .transpose()
    }

    /// The keys that sign for the profile's account, if the profile holds them.
    pub fn into_sender_private_key(self) -> CliTypedResult<Option<SenderPrivateKey>> {
        match self.hybrid_private_key()? {
            Some(key) => Ok(Some(SenderPrivateKey::Hybrid(key))),
            None => Ok(self.private_key.map(SenderPrivateKey::Single)),
        }
    }

    /// The public keys of [`Self::into_sender_private_key`], or the profile's
    /// `public_key` if it holds no private key.
    pub fn sender_public_key(&self) -> CliTypedResult<Option<SenderPublicKey>> {
        match self.hybrid_private_key()? {
            Some(key) => Ok(Some(SenderPublicKey::Hybrid(key.public_key()))),
            None => Ok(self.public_key.clone().map(SenderPublicKey::Single)),
        }
    }

    /// The Ed25519 private key that the keys of a hybrid account are derived
    /// from, if the profile has `authentication: hybrid`.
    fn hybrid_ed25519_key(&self) -> CliTypedResult<Option<&Ed25519PrivateKey>> {
        let Some(authentication) = self.authentication else {
            return Ok(None);
        };
        match authentication {
            ProfileAuthentication::Hybrid {
                derivation_scheme: DerivationScheme::Ed25519HkdfSha512V1,
            } => {},
        }
        let invalid = |problem: &str| {
            Err(CliError::CommandArgumentError(format!(
                "The profile has `authentication: hybrid`, but {}. Its post-quantum key is \
                 derived from its Ed25519 `private_key`",
                problem
            )))
        };
        if self.derivation_path.is_some() {
            return invalid("its key is on a Ledger device");
        }
        let key = match &self.private_key {
            Some(AccountPrivateKey::Ed25519(key)) => key,
            Some(AccountPrivateKey::SlhDsaSha2_128s(_) | AccountPrivateKey::MlDsa44(_)) => {
                return invalid("its `private_key` is not an Ed25519 key")
            },
            None => return invalid("it has no `private_key`"),
        };
        let public_key = AccountPublicKey::Ed25519(key.public_key());
        if self
            .public_key
            .as_ref()
            .is_some_and(|key| *key != public_key)
        {
            return invalid("its `public_key` is not the key of its `private_key`");
        }
        Ok(Some(key))
    }
}
