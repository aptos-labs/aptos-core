// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Keys of hybrid accounts: a 2-of-2 `MultiKey` of an Ed25519 key, then the
//! SLH-DSA-SHA2-128s key derived from its private key. `aptos account
//! upgrade-to-post-quantum` rotates an Ed25519 account to one. Petra derives the
//! same key and orders the keys the same way, so the CLI and Petra can each sign
//! for an account that the other upgraded.
//!
//! [Read about the derivation](https://alinush.github.io/post-quantum-aptos#derive-slh-dsa-from-ed25519)

use crate::{
    AccountPrivateKey, AccountPublicKey, CliError, CliTypedResult, ProfileAuthentication,
    ProfileConfig, ProfileSigner, ProfileSignerSource,
};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    hkdf::Hkdf,
    slh_dsa_sha2_128s, PrivateKey,
};
use aptos_types::{
    account_address::AccountAddress,
    transaction::authenticator::{AnyPublicKey, AuthenticationKey, MultiKey},
};
use sha2::Sha512;

const HKDF_SALT: &[u8] = b"aptos-slh-dsa-sha2-128s-v1";
const HKDF_INFO: &[u8] = b"SLH-DSA-SHA2-128s private key from Ed25519 private key";

/// Both keys sign every transaction.
const SIGNATURES_REQUIRED: u8 = 2;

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

    /// The signers of a profile: the Ed25519 key at index 0 and the
    /// SLH-DSA-SHA2-128s key at index 1 of [`HybridPublicKey::authentication`].
    pub fn into_signers(self) -> Vec<ProfileSigner> {
        let signer = |public_key_index, private_key| ProfileSigner {
            public_key_index,
            source: ProfileSignerSource::LocalKey { private_key },
        };
        vec![
            signer(0, AccountPrivateKey::Ed25519(self.ed25519)),
            signer(1, AccountPrivateKey::SlhDsaSha2_128s(self.slh_dsa)),
        ]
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

    /// The account's authentication as a profile holds it, in the order of
    /// [`Self::multi_key`].
    pub fn authentication(&self) -> ProfileAuthentication {
        ProfileAuthentication::MultiKey {
            public_keys: vec![
                AccountPublicKey::Ed25519(self.ed25519.clone()),
                AccountPublicKey::SlhDsaSha2_128s(self.slh_dsa.clone()),
            ],
            threshold: SIGNATURES_REQUIRED,
        }
    }
}

impl ProfileConfig {
    /// Makes the profile sign for the hybrid account at `address` with both of
    /// its keys, in place of any key the profile had.
    pub fn set_hybrid_key(&mut self, key: HybridPrivateKey, address: AccountAddress) {
        self.private_key = None;
        self.public_key = None;
        self.derivation_path = None;
        self.authentication = Some(key.public_key().authentication());
        self.signers = key.into_signers();
        // An upgraded account keeps its address, which differs from the one of its keys.
        self.account = Some(address);
    }
}
