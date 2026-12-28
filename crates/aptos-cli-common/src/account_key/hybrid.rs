// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Keys of hybrid accounts: a 2-of-2 `MultiKey` of an Ed25519 key, then the
//! SLH-DSA-SHA2-128s key derived from its private key. `aptos account pq-migrate`
//! rotates an Ed25519 account to one. Petra derives the same key and orders the
//! keys the same way, so the CLI and Petra can each sign for an account that the
//! other migrated.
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

/// Public key index of the Ed25519 key in [`HybridPublicKey::authentication`].
const ED25519_INDEX: u8 = 0;
/// Public key index of the SLH-DSA-SHA2-128s key in [`HybridPublicKey::authentication`].
const SLH_DSA_INDEX: u8 = 1;

impl ProfileConfig {
    /// Adds what the profile lacks to sign for the hybrid account at `address` with both keys
    /// of `key`: the `multi_key` `authentication`, the SLH-DSA-SHA2-128s key as a `local_key`
    /// signer, and the Ed25519 key in the legacy `private_key` and `public_key`, unless a signer
    /// already holds it. Fields that the profile already has are kept as they are, so an older
    /// CLI still reads the Ed25519 key. Returns an error for a profile that holds other keys.
    pub fn add_hybrid_key(
        &mut self,
        key: HybridPrivateKey,
        address: AccountAddress,
    ) -> CliTypedResult<()> {
        let public_key = key.public_key();
        self.check_hybrid_key_fits(&public_key)?;
        if !self.has_signer(ED25519_INDEX) {
            let ed25519 = AccountPrivateKey::Ed25519(key.ed25519);
            self.public_key.get_or_insert_with(|| ed25519.public_key());
            self.private_key.get_or_insert(ed25519);
        }
        if !self.has_signer(SLH_DSA_INDEX) {
            self.signers.push(ProfileSigner {
                public_key_index: SLH_DSA_INDEX,
                source: ProfileSignerSource::LocalKey {
                    private_key: AccountPrivateKey::SlhDsaSha2_128s(key.slh_dsa),
                },
            });
        }
        self.authentication = Some(public_key.authentication());
        // A migrated account keeps its address, which differs from the one of its keys.
        self.account = Some(address);
        self.validate()
    }

    /// Returns an error unless the profile's keys are those of `public_key`: its legacy key is
    /// the Ed25519 key, and its `authentication` is the Ed25519 key or the hybrid account.
    fn check_hybrid_key_fits(&self, public_key: &HybridPublicKey) -> CliTypedResult<()> {
        let ed25519 = AccountPublicKey::Ed25519(public_key.ed25519.clone());
        let conflict = |what: &str| {
            Err(CliError::CommandArgumentError(format!(
                "The profile's {} is not the Ed25519 key of the post-quantum account, so the CLI \
                 does not add the account's keys to it",
                what
            )))
        };
        if self.derivation_path.is_some() {
            return conflict("Ledger `derivation_path`");
        }
        if self.legacy_public_key().is_some_and(|key| key != ed25519) {
            return conflict("legacy key");
        }
        let auth_key = match &self.authentication {
            Some(auth) => auth.authentication_key()?,
            None => return Ok(()),
        };
        if auth_key != AuthenticationKey::ed25519(&public_key.ed25519)
            && auth_key != public_key.authentication_key()
        {
            return conflict("`authentication`");
        }
        Ok(())
    }

    /// Whether all of the profile's keys follow from its legacy `private_key`, so that
    /// `aptos init` can set the profile up again from that key without losing one: the profile
    /// has no `authentication`, or it has the one of the hybrid account of its Ed25519
    /// `private_key` and signers for the derived SLH-DSA-SHA2-128s key only, as
    /// `aptos account pq-migrate` leaves it.
    pub fn keys_follow_from_legacy_key(&self) -> CliTypedResult<bool> {
        let auth_key = match &self.authentication {
            Some(auth) => auth.authentication_key()?,
            None => return Ok(true),
        };
        let ed25519 = match &self.private_key {
            Some(AccountPrivateKey::Ed25519(key)) => key,
            Some(AccountPrivateKey::SlhDsaSha2_128s(_) | AccountPrivateKey::MlDsa44(_)) | None => {
                return Ok(false)
            },
        };
        let hybrid = HybridPrivateKey::derive(ed25519)?.public_key();
        let only_slh_dsa_signers = self
            .signers
            .iter()
            .all(|signer| signer.public_key_index == SLH_DSA_INDEX);
        Ok(auth_key == hybrid.authentication_key() && only_slh_dsa_signers)
    }

    fn has_signer(&self, public_key_index: u8) -> bool {
        self.signers
            .iter()
            .any(|signer| signer.public_key_index == public_key_index)
    }
}
