// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The ML-DSA-44 private key: its expanded signing key, constructors, signing and trait impls.

#[cfg(any(test, feature = "fuzzing"))]
use crate::test_utils::{self, KeyPair};
use crate::{
    hash::CryptoHash,
    ml_dsa_44::{PublicKey, Signature, PRIVATE_KEY_LENGTH, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH},
    traits::{PrivateKey as PrivateKeyTrait, *},
};
use aptos_crypto_derive::{key_name, DeserializeKey, SerializeKey, SilentDebug, SilentDisplay};
use aptos_mldsa_native as mldsa;
use core::convert::TryFrom;
use rand::{rngs::OsRng, RngCore};
use serde::Serialize;
use zeroize::{Zeroize, Zeroizing};

/// Length of the expanded FIPS 204 ML-DSA-44 signing key (`skEncode`), which is never serialized.
const EXPANDED_KEY_LENGTH: usize = mldsa::SECRET_KEY_BYTES;

/// The expanded FIPS 204 signing key `skEncode(ρ, K, tr, s1, s2, t0)`, on the heap (so that moving
/// a [`PrivateKey`] does not copy it around the stack) and zeroized on drop.
struct ExpandedKey(Box<[u8; EXPANDED_KEY_LENGTH]>);

impl Drop for ExpandedKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(any(test, feature = "cloneable-private-keys"))]
impl Clone for ExpandedKey {
    fn clone(&self) -> Self {
        ExpandedKey(self.0.clone())
    }
}

/// A ML-DSA-44 private key (signing key).
///
/// Internally, this holds the 32-byte FIPS 204 seed `ξ` (the only serialized form of the key), the
/// expanded signing key that `ML-DSA.KeyGen_internal(ξ)` deterministically derives from it, and the
/// matching public key.
#[derive(DeserializeKey, SerializeKey, SilentDebug, SilentDisplay)]
#[key_name("MlDsa44_PrivateKey")]
pub struct PrivateKey {
    /// The FIPS 204 key-generation seed `ξ`; zeroized on drop.
    seed: Zeroizing<[u8; PRIVATE_KEY_LENGTH]>,
    /// The expanded signing key derived from `seed`; zeroized on drop.
    expanded: ExpandedKey,
    /// The public key derived from `seed`.
    pub(super) public_key: PublicKey,
}

#[cfg(feature = "assert-private-keys-not-cloneable")]
static_assertions::assert_not_impl_any!(PrivateKey: Clone);

#[cfg(any(test, feature = "cloneable-private-keys"))]
impl Clone for PrivateKey {
    fn clone(&self) -> Self {
        // Cheaper than our deserialization, which would re-expand the seed.
        PrivateKey {
            seed: self.seed.clone(),
            expanded: self.expanded.clone(),
            public_key: self.public_key.clone(),
        }
    }
}

impl PrivateKey {
    /// The length of the PrivateKey
    pub const LENGTH: usize = PRIVATE_KEY_LENGTH;

    /// Serialize a PrivateKey: returns the 32-byte FIPS 204 seed `ξ`.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.seed.to_vec()
    }

    /// Deterministically derives the key pair from the 32-byte FIPS 204 seed `ξ`
    /// (`ML-DSA.KeyGen_internal`).
    fn from_seed(
        seed: Zeroizing<[u8; PRIVATE_KEY_LENGTH]>,
    ) -> std::result::Result<PrivateKey, CryptoMaterialError> {
        let mut expanded = ExpandedKey(Box::new([0u8; EXPANDED_KEY_LENGTH]));
        let mut public_key = Box::new([0u8; PUBLIC_KEY_LENGTH]);
        // Cannot fail with mldsa-native's configuration in `aptos-mldsa-native` (no custom
        // allocator, no pairwise consistency test); mapped to an error rather than a panic anyway.
        mldsa::keypair_from_seed(&seed, &mut public_key, &mut expanded.0)
            .map_err(|_| CryptoMaterialError::DeserializationError)?;
        Ok(PrivateKey {
            seed,
            expanded,
            public_key: PublicKey(public_key),
        })
    }

    /// Deserialize a PrivateKey: there are no validation checks beyond length checks, since every
    /// 32-byte string is a valid seed. The input bytes should be PRIVATE_KEY_LENGTH (32 bytes).
    pub(crate) fn from_bytes_unchecked(
        bytes: &[u8],
    ) -> std::result::Result<PrivateKey, CryptoMaterialError> {
        if bytes.len() != PRIVATE_KEY_LENGTH {
            return Err(CryptoMaterialError::WrongLengthError);
        }
        let mut seed = Zeroizing::new([0u8; PRIVATE_KEY_LENGTH]);
        seed.copy_from_slice(bytes);
        PrivateKey::from_seed(seed)
    }

    /// Private function aimed at minimizing code duplication between sign
    /// methods of the SigningKey implementation. This should remain private.
    ///
    /// Pure ML-DSA-44 (FIPS 204, Algorithm 2) with an empty context string. Hedged: draws fresh
    /// signing randomness `rnd` from the OS RNG for every call.
    fn sign_arbitrary_message(&self, message: &[u8]) -> Signature {
        let mut rnd = Zeroizing::new([0u8; mldsa::RND_BYTES]);
        OsRng.fill_bytes(rnd.as_mut_slice());
        self.sign_arbitrary_message_with_rnd(message, &rnd)
    }

    /// Pure ML-DSA-44 signing with an empty context string and the given signing randomness
    /// `rnd` (all zeros gives FIPS 204's deterministic variant).
    pub(crate) fn sign_arbitrary_message_with_rnd(
        &self,
        message: &[u8],
        rnd: &[u8; mldsa::RND_BYTES],
    ) -> Signature {
        let mut signature = Box::new([0u8; SIGNATURE_LENGTH]);
        // The only failure mldsa-native can report here is running out of signing attempts,
        // which has probability below 2^-256 (FIPS 204, Appendix C).
        mldsa::sign(&mut signature, message, &[], rnd, &self.expanded.0)
            .expect("ML-DSA-44 signing with a well-formed key should never fail");
        Signature(signature)
    }
}

impl PrivateKeyTrait for PrivateKey {
    type PublicKeyMaterial = PublicKey;
}

impl SigningKey for PrivateKey {
    type SignatureMaterial = Signature;
    type VerifyingKeyMaterial = PublicKey;

    fn sign<T: CryptoHash + Serialize>(
        &self,
        message: &T,
    ) -> Result<Signature, CryptoMaterialError> {
        Ok(PrivateKey::sign_arbitrary_message(
            self,
            signing_message(message)?.as_ref(),
        ))
    }

    #[cfg(any(test, feature = "fuzzing"))]
    fn sign_arbitrary_message(&self, message: &[u8]) -> Signature {
        PrivateKey::sign_arbitrary_message(self, message)
    }
}

impl Uniform for PrivateKey {
    /// Generate a random private key from a cryptographically-secure RNG.
    ///
    /// Draws the 32-byte seed `ξ` from `rng` and expands it, so key generation is deterministic
    /// given the RNG (this is FIPS 204's `ML-DSA.KeyGen`, with `rng` as the RBG).
    fn generate<R>(rng: &mut R) -> Self
    where
        R: ::rand::RngCore + ::rand::CryptoRng,
    {
        let mut seed = Zeroizing::new([0u8; PRIVATE_KEY_LENGTH]);
        rng.fill_bytes(seed.as_mut_slice());
        PrivateKey::from_seed(seed).expect("ML-DSA-44 key expansion from a 32-byte seed")
    }
}

impl PartialEq<Self> for PrivateKey {
    fn eq(&self, other: &Self) -> bool {
        // The expanded key is a deterministic function of the seed.
        self.seed == other.seed
    }
}

impl Eq for PrivateKey {}

impl TryFrom<&[u8]> for PrivateKey {
    type Error = CryptoMaterialError;

    /// Deserialize a PrivateKey. This method will check for private key validity: i.e.,
    /// correct key length.
    fn try_from(bytes: &[u8]) -> std::result::Result<PrivateKey, CryptoMaterialError> {
        PrivateKey::from_bytes_unchecked(bytes)
    }
}

impl Length for PrivateKey {
    fn length(&self) -> usize {
        Self::LENGTH
    }
}

impl ValidCryptoMaterial for PrivateKey {
    const AIP_80_PREFIX: &'static str = "ml-dsa-44-priv-";

    fn to_bytes(&self) -> Vec<u8> {
        self.to_bytes()
    }
}

/// Produces a uniformly random ML-DSA-44 keypair from a seed
#[cfg(any(test, feature = "fuzzing"))]
pub fn keypair_strategy(
) -> impl proptest::strategy::Strategy<Value = KeyPair<PrivateKey, PublicKey>> {
    test_utils::uniform_keypair_strategy::<PrivateKey, PublicKey>()
}
