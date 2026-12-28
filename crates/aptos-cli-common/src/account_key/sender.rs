// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The keys that sign as the sender of a transaction that the CLI submits or
//! simulates: one key, or the locally held keys of a `MultiKey` account.

use super::{AccountPrivateKey, AccountPublicKey};
use crate::{CliError, CliTypedResult, KeyType};
use aptos_crypto::{
    ed25519::{Ed25519PublicKey, Ed25519Signature, ED25519_SIGNATURE_LENGTH},
    ml_dsa_44, slh_dsa_sha2_128s,
};
use aptos_types::transaction::{
    authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, MultiKey, MultiKeyAuthenticator,
    },
    RawTransaction, SignedTransaction,
};

/// The public keys that sign as the sender of a transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SenderPublicKey {
    /// An Ed25519 key, which signs with an Ed25519 authenticator, or any other
    /// key, which signs with a `SingleKey` authenticator.
    Single(AccountPublicKey),
    /// The ordered keys of a `MultiKey` account, of which the keys at
    /// `signer_indices`, in ascending order, sign.
    MultiKey {
        public_keys: Vec<AccountPublicKey>,
        threshold: u8,
        signer_indices: Vec<u8>,
    },
}

/// The private keys that sign as the sender of a transaction.
#[derive(Debug)]
pub enum SenderPrivateKey {
    /// A key that signs as in [`SenderPublicKey::Single`].
    Single(AccountPrivateKey),
    /// The ordered keys of a `MultiKey` account, and the private keys that
    /// sign, each with the index of its public key, in ascending order of index.
    MultiKey {
        public_keys: Vec<AccountPublicKey>,
        threshold: u8,
        private_keys: Vec<(u8, AccountPrivateKey)>,
    },
}

impl SenderPrivateKey {
    pub fn public_key(&self) -> SenderPublicKey {
        match self {
            Self::Single(key) => SenderPublicKey::Single(key.public_key()),
            Self::MultiKey {
                public_keys,
                threshold,
                private_keys,
            } => SenderPublicKey::MultiKey {
                public_keys: public_keys.clone(),
                threshold: *threshold,
                signer_indices: private_keys.iter().map(|(index, _)| *index).collect(),
            },
        }
    }
}

impl SenderPublicKey {
    /// Returns the Ed25519 key, or an error saying that `purpose` needs one.
    pub fn try_into_ed25519(self, purpose: &str) -> CliTypedResult<Ed25519PublicKey> {
        match self {
            Self::Single(key) => key.try_into_ed25519(purpose),
            Self::MultiKey { .. } => Err(CliError::CommandArgumentError(format!(
                "{} only supports {} keys, but the account signs with a MultiKey",
                purpose,
                KeyType::Ed25519
            ))),
        }
    }

    /// Wraps `raw_txn` with all-zero signatures of the keys that sign, which
    /// only a simulation accepts.
    pub fn simulation_transaction(
        &self,
        raw_txn: RawTransaction,
    ) -> CliTypedResult<SignedTransaction> {
        let (public_keys, threshold, signer_indices) = match self {
            Self::Single(key) => return key.simulation_transaction(raw_txn),
            Self::MultiKey {
                public_keys,
                threshold,
                signer_indices,
            } => (public_keys, *threshold, signer_indices),
        };
        let signatures = signer_indices
            .iter()
            .map(|index| {
                let key = public_keys.get(usize::from(*index)).ok_or_else(|| {
                    CliError::UnexpectedError(format!("No public key at signer index {}", index))
                })?;
                Ok((*index, zero_signature(key)?))
            })
            .collect::<CliTypedResult<Vec<_>>>()?;
        let authenticator =
            MultiKeyAuthenticator::new(multi_key(public_keys, threshold)?, signatures)?;
        Ok(SignedTransaction::new_single_sender(
            raw_txn,
            AccountAuthenticator::multi_key(authenticator),
        ))
    }
}

/// The `MultiKey` of `public_keys`, in their order, of which `threshold` sign.
pub fn multi_key(public_keys: &[AccountPublicKey], threshold: u8) -> CliTypedResult<MultiKey> {
    let public_keys = public_keys.iter().map(any_public_key).collect();
    MultiKey::new(public_keys, threshold)
        .map_err(|err| CliError::CommandArgumentError(format!("Invalid MultiKey: {}", err)))
}

fn any_public_key(key: &AccountPublicKey) -> AnyPublicKey {
    match key {
        AccountPublicKey::Ed25519(key) => AnyPublicKey::ed25519(key.clone()),
        AccountPublicKey::SlhDsaSha2_128s(key) => AnyPublicKey::slh_dsa_sha2_128s(key.clone()),
        AccountPublicKey::MlDsa44(key) => AnyPublicKey::ml_dsa_44(key.clone()),
    }
}

/// An all-zero signature of the type that `key` signs with.
fn zero_signature(key: &AccountPublicKey) -> CliTypedResult<AnySignature> {
    Ok(match key {
        AccountPublicKey::Ed25519(_) => {
            let signature = [0u8; ED25519_SIGNATURE_LENGTH];
            AnySignature::ed25519(Ed25519Signature::try_from(signature.as_ref())?)
        },
        AccountPublicKey::SlhDsaSha2_128s(_) => {
            let signature = [0u8; slh_dsa_sha2_128s::SIGNATURE_LENGTH];
            let signature = slh_dsa_sha2_128s::Signature::try_from(signature.as_ref())?;
            AnySignature::slh_dsa_sha2_128s(signature)
        },
        AccountPublicKey::MlDsa44(_) => {
            let signature = [0u8; ml_dsa_44::SIGNATURE_LENGTH];
            AnySignature::ml_dsa_44(ml_dsa_44::Signature::try_from(signature.as_ref())?)
        },
    })
}
