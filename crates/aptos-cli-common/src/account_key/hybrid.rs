// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Keys of hybrid accounts: a 2-of-2 `MultiKey` of an Ed25519 key, then the
//! SLH-DSA-SHA2-128s key derived from its private key with derivation scheme
//! `ed25519-hkdf-sha512-v1`. Petra derives the same key and orders the keys the
//! same way, so the CLI and Petra can each sign for an account that the other
//! set up. Only the Ed25519 private key is stored; the SLH-DSA-SHA2-128s key is
//! derived again whenever the account signs.
//!
//! [Read about the derivation](https://alinush.github.io/post-quantum-aptos#derive-slh-dsa-from-ed25519)

use crate::{CliError, CliTypedResult};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey, Ed25519Signature, ED25519_SIGNATURE_LENGTH},
    hkdf::Hkdf,
    slh_dsa_sha2_128s, PrivateKey, SigningKey,
};
use aptos_types::transaction::{
    authenticator::{
        AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
        MultiKeyAuthenticator,
    },
    RawTransaction, SignedTransaction,
};
use sha2::Sha512;

const HKDF_SALT: &[u8] = b"aptos-slh-dsa-sha2-128s-v1";
const HKDF_INFO: &[u8] = b"SLH-DSA-SHA2-128s private key from Ed25519 private key";

/// Both keys sign every transaction.
const SIGNATURES_REQUIRED: u8 = 2;
/// Index of the Ed25519 key in the account's `MultiKey`.
const ED25519_INDEX: u8 = 0;
/// Index of the SLH-DSA-SHA2-128s key in the account's `MultiKey`.
const SLH_DSA_INDEX: u8 = 1;

/// The private keys of a hybrid account.
#[derive(Debug)]
pub struct HybridPrivateKey {
    ed25519: Ed25519PrivateKey,
    slh_dsa: slh_dsa_sha2_128s::PrivateKey,
}

impl HybridPrivateKey {
    /// Derives the hybrid of `ed25519`. Its SLH-DSA-SHA2-128s private key is 48
    /// bytes of HKDF-SHA512 of the 32-byte Ed25519 private key: SK.seed, SK.prf
    /// and PK.seed.
    pub fn derive(ed25519: &Ed25519PrivateKey) -> CliTypedResult<Self> {
        let ed25519_bytes = ed25519.to_bytes();
        let derived = Hkdf::<Sha512>::extract_then_expand(
            Some(HKDF_SALT),
            &ed25519_bytes,
            Some(HKDF_INFO),
            slh_dsa_sha2_128s::PrivateKey::LENGTH,
        )
        .map_err(|err| CliError::UnexpectedError(format!("HKDF failed: {}", err)))?;
        Ok(Self {
            ed25519: Ed25519PrivateKey::try_from(ed25519_bytes.as_ref())?,
            slh_dsa: slh_dsa_sha2_128s::PrivateKey::try_from(derived.as_slice())?,
        })
    }

    pub fn public_key(&self) -> HybridPublicKey {
        HybridPublicKey {
            ed25519: self.ed25519.public_key(),
            slh_dsa: self.slh_dsa.public_key(),
        }
    }

    /// Signs `raw_txn` with both keys.
    pub fn sign_transaction(&self, raw_txn: RawTransaction) -> CliTypedResult<SignedTransaction> {
        let ed25519 = AnySignature::ed25519(self.ed25519.sign(&raw_txn)?);
        let slh_dsa = AnySignature::slh_dsa_sha2_128s(self.slh_dsa.sign(&raw_txn)?);
        self.public_key()
            .signed_transaction(raw_txn, ed25519, slh_dsa)
    }

    /// The SLH-DSA-SHA2-128s private key.
    #[cfg(test)]
    pub(crate) fn slh_dsa(&self) -> &slh_dsa_sha2_128s::PrivateKey {
        &self.slh_dsa
    }
}

/// The public keys of a hybrid account.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HybridPublicKey {
    ed25519: Ed25519PublicKey,
    slh_dsa: slh_dsa_sha2_128s::PublicKey,
}

impl HybridPublicKey {
    pub fn ed25519(&self) -> &Ed25519PublicKey {
        &self.ed25519
    }

    pub fn slh_dsa(&self) -> &slh_dsa_sha2_128s::PublicKey {
        &self.slh_dsa
    }

    /// The account's `MultiKey`: the Ed25519 key, then the SLH-DSA-SHA2-128s
    /// key, with both signatures required. The authentication key depends on
    /// the order of the keys.
    pub fn multi_key(&self) -> MultiKey {
        let public_keys = vec![
            AnyPublicKey::ed25519(self.ed25519.clone()),
            AnyPublicKey::slh_dsa_sha2_128s(self.slh_dsa.clone()),
        ];
        MultiKey::new(public_keys, SIGNATURES_REQUIRED)
            .expect("Two keys with two signatures required are a valid MultiKey")
    }

    pub fn authentication_key(&self) -> AuthenticationKey {
        AuthenticationKey::multi_key(self.multi_key())
    }

    /// Wraps `raw_txn` with all-zero signatures, which only a simulation accepts.
    pub fn simulation_transaction(
        &self,
        raw_txn: RawTransaction,
    ) -> CliTypedResult<SignedTransaction> {
        let ed25519 = Ed25519Signature::try_from([0u8; ED25519_SIGNATURE_LENGTH].as_ref())?;
        let slh_dsa = [0u8; slh_dsa_sha2_128s::SIGNATURE_LENGTH];
        let slh_dsa = slh_dsa_sha2_128s::Signature::try_from(slh_dsa.as_ref())?;
        self.signed_transaction(
            raw_txn,
            AnySignature::ed25519(ed25519),
            AnySignature::slh_dsa_sha2_128s(slh_dsa),
        )
    }

    fn signed_transaction(
        &self,
        raw_txn: RawTransaction,
        ed25519: AnySignature,
        slh_dsa: AnySignature,
    ) -> CliTypedResult<SignedTransaction> {
        let signatures = vec![(ED25519_INDEX, ed25519), (SLH_DSA_INDEX, slh_dsa)];
        let authenticator = MultiKeyAuthenticator::new(self.multi_key(), signatures)?;
        Ok(SignedTransaction::new_single_sender(
            raw_txn,
            AccountAuthenticator::multi_key(authenticator),
        ))
    }
}
