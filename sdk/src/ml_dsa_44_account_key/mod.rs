// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The ML-DSA-44 (FIPS 204) key of a SingleKey account.

use crate::types::transaction::{
    authenticator::{AnyPublicKey, AuthenticationKey},
    RawTransaction, SignedTransaction,
};
use aptos_crypto::{ml_dsa_44, Uniform};

/// An ML-DSA-44 key pair and the SingleKey authentication key it derives.
#[derive(Debug)]
pub struct MlDsa44AccountKey {
    private_key: ml_dsa_44::PrivateKey,
    public_key: ml_dsa_44::PublicKey,
    authentication_key: AuthenticationKey,
}

impl MlDsa44AccountKey {
    pub fn generate<R>(rng: &mut R) -> Self
    where
        R: rand::RngCore + rand::CryptoRng,
    {
        Self::from_private_key(ml_dsa_44::PrivateKey::generate(rng))
    }

    pub fn from_private_key(private_key: ml_dsa_44::PrivateKey) -> Self {
        let public_key = ml_dsa_44::PublicKey::from(&private_key);
        let authentication_key =
            AuthenticationKey::any_key(AnyPublicKey::ml_dsa_44(public_key.clone()));
        Self {
            private_key,
            public_key,
            authentication_key,
        }
    }

    pub fn private_key(&self) -> &ml_dsa_44::PrivateKey {
        &self.private_key
    }

    pub fn public_key(&self) -> &ml_dsa_44::PublicKey {
        &self.public_key
    }

    pub fn authentication_key(&self) -> AuthenticationKey {
        self.authentication_key
    }

    /// Signs `txn` with a SingleKey ML-DSA-44 authenticator.
    pub fn sign_transaction(&self, txn: RawTransaction) -> SignedTransaction {
        txn.sign_ml_dsa_44(&self.private_key, self.public_key.clone())
            .expect("Signing a txn can't fail")
            .into_inner()
    }
}

#[cfg(test)]
mod tests;
