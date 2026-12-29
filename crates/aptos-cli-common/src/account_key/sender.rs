// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The keys that sign as the sender of the transactions that the CLI submits
//! and simulates: one key, or both keys of a hybrid account.

use super::{AccountPrivateKey, AccountPublicKey, HybridPrivateKey, HybridPublicKey};
use crate::{CliError, CliTypedResult, KeyType};
use aptos_crypto::ed25519::Ed25519PublicKey;
use aptos_types::{
    account_address::AccountAddress,
    transaction::{RawTransaction, SignedTransaction},
};

/// The private keys that sign as the sender of a transaction.
#[derive(Debug)]
pub enum SenderPrivateKey {
    /// An Ed25519 key, which signs with an Ed25519 authenticator, or any other
    /// key, which signs with a `SingleKey` authenticator.
    Single(AccountPrivateKey),
    /// The keys of a hybrid account, which both sign.
    Hybrid(HybridPrivateKey),
}

/// The public keys that sign as the sender of a transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SenderPublicKey {
    Single(AccountPublicKey),
    Hybrid(HybridPublicKey),
}

impl SenderPrivateKey {
    pub fn public_key(&self) -> SenderPublicKey {
        match self {
            Self::Single(key) => SenderPublicKey::Single(key.public_key()),
            Self::Hybrid(key) => SenderPublicKey::Hybrid(key.public_key()),
        }
    }
}

impl From<AccountPrivateKey> for SenderPrivateKey {
    fn from(key: AccountPrivateKey) -> Self {
        Self::Single(key)
    }
}

impl SenderPublicKey {
    /// The address of an account that has not rotated these keys.
    pub fn account_address(&self) -> AccountAddress {
        match self {
            Self::Single(key) => key.account_address(),
            Self::Hybrid(key) => key.authentication_key().account_address(),
        }
    }

    /// Returns the Ed25519 key, or an error saying that `purpose` needs one.
    pub fn try_into_ed25519(self, purpose: &str) -> CliTypedResult<Ed25519PublicKey> {
        match self {
            Self::Single(key) => key.try_into_ed25519(purpose),
            Self::Hybrid(_) => Err(CliError::CommandArgumentError(format!(
                "{} only supports {} keys, but the account is a post-quantum account",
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
        match self {
            Self::Single(key) => key.simulation_transaction(raw_txn),
            Self::Hybrid(key) => key.simulation_transaction(raw_txn),
        }
    }
}
