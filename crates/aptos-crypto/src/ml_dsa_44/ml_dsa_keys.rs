// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! This file implements traits for ML-DSA-44 private keys and public keys.

#[cfg(any(test, feature = "fuzzing"))]
use crate::test_utils::{self, KeyPair};
use crate::{
    hash::CryptoHash,
    ml_dsa_44::{Signature, PRIVATE_KEY_LENGTH, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH},
    traits::{PrivateKey as PrivateKeyTrait, PublicKey as PublicKeyTrait, *},
};
use aptos_crypto_derive::{key_name, DeserializeKey, SerializeKey, SilentDebug, SilentDisplay};
use aws_lc_rs::signature::{KeyPair as AwsLcKeyPair, PqdsaKeyPair, ML_DSA_44_SIGNING};
use core::convert::TryFrom;
#[cfg(any(test, feature = "fuzzing"))]
use proptest::prelude::*;
use serde::Serialize;
use std::fmt;
use zeroize::Zeroizing;

/// A ML-DSA-44 private key (signing key).
///
/// Internally, this holds the 32-byte FIPS 204 seed `ξ` (the only serialized form of the key) and
/// the key pair that AWS-LC deterministically expands from it via `ML-DSA.KeyGen_internal(ξ)`.
#[derive(DeserializeKey, SerializeKey, SilentDebug, SilentDisplay)]
#[key_name("MlDsa44_PrivateKey")]
pub struct PrivateKey {
    /// The FIPS 204 key-generation seed `ξ`; zeroized on drop.
    seed: Zeroizing<[u8; PRIVATE_KEY_LENGTH]>,
    /// The key pair expanded from `seed`. AWS-LC owns (and cleanses on free) the 2,560-byte
    /// expanded signing key.
    key_pair: PqdsaKeyPair,
}

#[cfg(feature = "assert-private-keys-not-cloneable")]
static_assertions::assert_not_impl_any!(PrivateKey: Clone);

#[cfg(any(test, feature = "cloneable-private-keys"))]
impl Clone for PrivateKey {
    fn clone(&self) -> Self {
        // Cheaper than our deserialization, which would re-expand the seed.
        PrivateKey {
            seed: self.seed.clone(),
            key_pair: self.key_pair.clone(),
        }
    }
}

/// A ML-DSA-44 public key (verifying key): the raw 1,312-byte FIPS 204 `pkEncode(ρ, t1)`.
///
/// Every 1,312-byte string is a valid encoding (`t1` coefficients are 10-bit values), so the only
/// deserialization check is the length.
#[derive(DeserializeKey, Clone, SerializeKey, PartialEq, Eq)]
#[key_name("MlDsa44_PublicKey")]
pub struct PublicKey(pub(crate) Box<[u8; PUBLIC_KEY_LENGTH]>);

#[cfg(any(test, feature = "fuzzing"))]
impl<'a> arbitrary::Arbitrary<'a> for PublicKey {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let bytes: [u8; PUBLIC_KEY_LENGTH] = u.arbitrary()?;
        PublicKey::from_bytes_unchecked(&bytes).map_err(|_| arbitrary::Error::IncorrectFormat)
    }
}

impl PrivateKey {
    /// The length of the PrivateKey
    pub const LENGTH: usize = PRIVATE_KEY_LENGTH;

    /// Serialize a PrivateKey: returns the 32-byte FIPS 204 seed `ξ`.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.seed.to_vec()
    }

    /// Deterministically derives the key pair from the 32-byte FIPS 204 seed `ξ`.
    fn from_seed(
        seed: Zeroizing<[u8; PRIVATE_KEY_LENGTH]>,
    ) -> std::result::Result<PrivateKey, CryptoMaterialError> {
        let key_pair = PqdsaKeyPair::from_seed(&ML_DSA_44_SIGNING, seed.as_slice())
            .map_err(|_| CryptoMaterialError::DeserializationError)?;
        Ok(PrivateKey { seed, key_pair })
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
    /// Pure ML-DSA-44 (FIPS 204, Algorithm 2) with an empty context string. Hedged: AWS-LC
    /// draws fresh signing randomness `rnd` for every call.
    fn sign_arbitrary_message(&self, message: &[u8]) -> Signature {
        let mut signature = Box::new([0u8; SIGNATURE_LENGTH]);
        let len = self
            .key_pair
            .sign(message, signature.as_mut_slice())
            .expect("ML-DSA-44 signing with a well-formed key pair should never fail");
        assert_eq!(
            len, SIGNATURE_LENGTH,
            "unexpected ML-DSA-44 signature length"
        );
        Signature(signature)
    }
}

impl PublicKey {
    /// Serialize a PublicKey
    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.to_vec()
    }

    /// Returns the raw 1,312-byte FIPS 204 encoding of this public key.
    pub(crate) fn as_bytes(&self) -> &[u8; PUBLIC_KEY_LENGTH] {
        &self.0
    }

    /// Deserialize a PublicKey, checking the expected key size.
    pub(crate) fn from_bytes_unchecked(
        bytes: &[u8],
    ) -> std::result::Result<PublicKey, CryptoMaterialError> {
        let bytes: [u8; PUBLIC_KEY_LENGTH] = bytes
            .try_into()
            .map_err(|_| CryptoMaterialError::WrongLengthError)?;
        Ok(PublicKey(Box::new(bytes)))
    }
}

///////////////////////
// PrivateKey Traits //
///////////////////////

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

//////////////////////
// PublicKey Traits //
//////////////////////

// Implementing From<&PrivateKey<...>> allows to derive a public key in a more elegant fashion
impl From<&PrivateKey> for PublicKey {
    fn from(private_key: &PrivateKey) -> Self {
        // AWS-LC caches the raw public key encoding in the key pair.
        PublicKey::from_bytes_unchecked(private_key.key_pair.public_key().as_ref())
            .expect("AWS-LC returns a 1,312-byte ML-DSA-44 public key")
    }
}

// We deduce PublicKey from this
impl PublicKeyTrait for PublicKey {
    type PrivateKeyMaterial = PrivateKey;
}

impl std::hash::Hash for PublicKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write(self.as_bytes());
    }
}

impl VerifyingKey for PublicKey {
    type SignatureMaterial = Signature;
    type SigningKeyMaterial = PrivateKey;
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(self.as_bytes()))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ml_dsa_44::PublicKey({})", self)
    }
}

impl TryFrom<&[u8]> for PublicKey {
    type Error = CryptoMaterialError;

    /// Deserialize a PublicKey.
    fn try_from(bytes: &[u8]) -> std::result::Result<PublicKey, CryptoMaterialError> {
        PublicKey::from_bytes_unchecked(bytes)
    }
}

impl Length for PublicKey {
    fn length(&self) -> usize {
        PUBLIC_KEY_LENGTH
    }
}

impl ValidCryptoMaterial for PublicKey {
    const AIP_80_PREFIX: &'static str = "ml-dsa-44-pub-";

    fn to_bytes(&self) -> Vec<u8> {
        self.to_bytes()
    }
}

/////////////
// Fuzzing //
/////////////

/// Produces a uniformly random ML-DSA-44 keypair from a seed
#[cfg(any(test, feature = "fuzzing"))]
pub fn keypair_strategy(
) -> impl proptest::strategy::Strategy<Value = KeyPair<PrivateKey, PublicKey>> {
    test_utils::uniform_keypair_strategy::<PrivateKey, PublicKey>()
}

/// Produces a uniformly random ML-DSA-44 public key
#[cfg(any(test, feature = "fuzzing"))]
impl proptest::arbitrary::Arbitrary for PublicKey {
    type Parameters = ();
    type Strategy = proptest::strategy::BoxedStrategy<Self>;

    fn arbitrary_with(_args: Self::Parameters) -> Self::Strategy {
        crate::test_utils::uniform_keypair_strategy::<PrivateKey, PublicKey>()
            .prop_map(|v| v.public_key)
            .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::{Signature as SignatureTrait, Uniform};
    use rand::{rngs::StdRng, SeedableRng};

    #[test]
    fn test_private_key_serialization_wrong_length() {
        // Test that deserializing with wrong length fails
        for len in [0, 1, PRIVATE_KEY_LENGTH - 1, PRIVATE_KEY_LENGTH + 1, 2560] {
            let bytes = vec![0u8; len];
            assert_eq!(
                PrivateKey::try_from(&bytes[..]),
                Err(CryptoMaterialError::WrongLengthError),
                "Should reject private keys of length {}",
                len
            );
        }
    }

    #[test]
    fn test_public_key_serialization_wrong_length() {
        for len in [0, 32, PUBLIC_KEY_LENGTH - 1, PUBLIC_KEY_LENGTH + 1, 1334] {
            let bytes = vec![0u8; len];
            assert_eq!(
                PublicKey::try_from(&bytes[..]),
                Err(CryptoMaterialError::WrongLengthError),
                "Should reject public keys of length {}",
                len
            );
        }
    }

    #[test]
    fn test_private_key_serialization_different_keys() {
        // Test that different bytes produce different keys
        let sk_bytes_1 = [0x01u8; PRIVATE_KEY_LENGTH];
        let sk_bytes_2 = [0x02u8; PRIVATE_KEY_LENGTH];

        let key1 =
            PrivateKey::try_from(&sk_bytes_1[..]).expect("Should create key from sk_bytes_1");
        let key2 =
            PrivateKey::try_from(&sk_bytes_2[..]).expect("Should create key from sk_bytes_2");

        // Get public keys
        let pubkey1: PublicKey = (&key1).into();
        let pubkey2: PublicKey = (&key2).into();

        // Different bytes should produce different public keys
        assert_ne!(
            pubkey1.to_bytes(),
            pubkey2.to_bytes(),
            "Different seed bytes should produce different public keys"
        );
    }

    #[test]
    fn test_private_key_generate_and_use() {
        // Test that generated keys can be used for signing and verification
        let mut rng = rand::thread_rng();
        let key = PrivateKey::generate(&mut rng);

        let pubkey: PublicKey = (&key).into();
        let test_message = b"test message";

        // Sign the message
        let signature = key.sign_arbitrary_message(test_message);

        // Verify the signature
        assert!(
            signature
                .verify_arbitrary_msg(test_message, &pubkey)
                .is_ok(),
            "Generated key should produce valid signatures"
        );

        // Verify wrong message fails
        assert!(
            signature
                .verify_arbitrary_msg(b"wrong message", &pubkey)
                .is_err(),
            "Signature should not verify for wrong message"
        );

        // Verify under a different public key fails
        let other_pubkey: PublicKey = (&PrivateKey::generate(&mut rng)).into();
        assert!(
            signature
                .verify_arbitrary_msg(test_message, &other_pubkey)
                .is_err(),
            "Signature should not verify under a different public key"
        );
    }

    #[test]
    fn test_private_key_uniform_generation_different() {
        // Test that two randomly generated private keys via Uniform trait are different
        let mut rng = rand::thread_rng();
        let key1 = PrivateKey::generate(&mut rng);
        let key2 = PrivateKey::generate(&mut rng);

        // Ensure the two keys are different
        assert_ne!(
            key1, key2,
            "Two randomly generated private keys should be different"
        );

        // Also verify their serialized bytes are different
        assert_ne!(
            key1.to_bytes(),
            key2.to_bytes(),
            "Serialized bytes of two randomly generated keys should be different"
        );

        // Verify their public keys are also different
        let pubkey1: PublicKey = (&key1).into();
        let pubkey2: PublicKey = (&key2).into();
        assert_ne!(
            pubkey1, pubkey2,
            "Public keys derived from two different private keys should be different"
        );
    }

    #[test]
    fn test_private_key_generation_is_deterministic_given_rng() {
        // Key generation only consumes the 32-byte seed from the RNG.
        let key1 = PrivateKey::generate(&mut StdRng::from_seed([7u8; 32]));
        let key2 = PrivateKey::generate(&mut StdRng::from_seed([7u8; 32]));
        assert_eq!(key1, key2);
        assert_eq!(PublicKey::from(&key1), PublicKey::from(&key2));

        let mut seed = [0u8; PRIVATE_KEY_LENGTH];
        ::rand::RngCore::fill_bytes(&mut StdRng::from_seed([7u8; 32]), &mut seed);
        assert_eq!(key1.to_bytes(), seed.to_vec());
    }

    #[test]
    fn test_private_key_serialization_round_trip() {
        // Create a random key
        let mut rng = rand::thread_rng();
        let original_sk = PrivateKey::generate(&mut rng);

        // Serialize the key
        let sk_bytes = original_sk.to_bytes();

        // Verify the sk_bytes length is PRIVATE_KEY_LENGTH
        assert_eq!(
            sk_bytes.len(),
            PRIVATE_KEY_LENGTH,
            "Serialized key should be exactly PRIVATE_KEY_LENGTH bytes"
        );

        // Deserialize the key
        let deserialized_sk = PrivateKey::try_from(&sk_bytes[..])
            .expect("Should be able to deserialize key from sk_bytes bytes");

        // Verify keys are the same and produce the same public key
        assert_eq!(original_sk, deserialized_sk, "Keys should be the same");

        let original_pubkey: PublicKey = (&original_sk).into();
        let deserialized_pubkey: PublicKey = (&deserialized_sk).into();
        assert_eq!(
            original_pubkey.to_bytes(),
            deserialized_pubkey.to_bytes(),
            "Deserialized key should produce the same public key"
        );

        // BCS (non-human-readable) and JSON (human-readable, AIP-80 style hex) round-trips.
        let bcs_bytes = bcs::to_bytes(&original_sk).unwrap();
        assert_eq!(bcs_bytes.len(), 1 + PRIVATE_KEY_LENGTH);
        assert_eq!(
            bcs::from_bytes::<PrivateKey>(&bcs_bytes).unwrap(),
            original_sk
        );
        let json = serde_json::to_string(&original_sk).unwrap();
        assert_eq!(
            serde_json::from_str::<PrivateKey>(&json).unwrap(),
            original_sk
        );
    }

    #[test]
    fn test_private_key_debug_and_display_are_silent() {
        let key = PrivateKey::try_from(&[0xABu8; PRIVATE_KEY_LENGTH][..]).unwrap();
        for s in [format!("{:?}", key), format!("{}", key)] {
            assert!(!s.to_lowercase().contains("abab"), "leaked secret: {}", s);
        }
    }

    #[test]
    fn test_public_key_serialization_round_trip() {
        // Pick a random SK
        let mut rng = rand::thread_rng();
        let sk = PrivateKey::generate(&mut rng);

        // Get its PK
        let original_pk: PublicKey = (&sk).into();

        // Serialize the PK
        let pk_bytes = original_pk.to_bytes();

        // Verify the pk_bytes length is PUBLIC_KEY_LENGTH
        assert_eq!(
            pk_bytes.len(),
            PUBLIC_KEY_LENGTH,
            "Serialized public key should be exactly PUBLIC_KEY_LENGTH bytes"
        );

        // Deserialize it back
        let deserialized_pk = PublicKey::try_from(&pk_bytes[..])
            .expect("Should be able to deserialize public key from bytes");

        assert_eq!(
            original_pk, deserialized_pk,
            "Deserialized public key should be equal to the original"
        );

        // BCS and JSON round-trips.
        let bcs_bytes = bcs::to_bytes(&original_pk).unwrap();
        assert_eq!(
            bcs::from_bytes::<PublicKey>(&bcs_bytes).unwrap(),
            original_pk
        );
        let json = serde_json::to_string(&original_pk).unwrap();
        assert_eq!(
            serde_json::from_str::<PublicKey>(&json).unwrap(),
            original_pk
        );
    }

    #[test]
    fn test_signature_serialization_round_trip() {
        // Pick a random keypair
        let mut rng = rand::thread_rng();
        let sk = PrivateKey::generate(&mut rng);
        let pk: PublicKey = (&sk).into();

        let message = [0x42u8; 32];

        // Sign the message and verify the signature
        let original_sig = sk.sign_arbitrary_message(&message);
        assert!(
            original_sig.verify_arbitrary_msg(&message, &pk).is_ok(),
            "Original signature should verify correctly"
        );

        // Serialize the signature
        let sig_bytes = original_sig.to_bytes();

        // Verify the sig_bytes length is SIGNATURE_LENGTH
        assert_eq!(
            sig_bytes.len(),
            Signature::LENGTH,
            "Serialized signature should be exactly SIGNATURE_LENGTH bytes"
        );

        // Deserialize it back
        let deserialized_sig = Signature::try_from(&sig_bytes[..])
            .expect("Should be able to deserialize signature from bytes");

        // assert_eq the two signatures
        assert_eq!(
            original_sig, deserialized_sig,
            "Deserialized signature should be equal to the original"
        );

        // Also verify the deserialized signature still verifies
        assert!(
            deserialized_sig.verify_arbitrary_msg(&message, &pk).is_ok(),
            "Deserialized signature should still verify correctly"
        );

        // BCS and JSON round-trips.
        let bcs_bytes = bcs::to_bytes(&original_sig).unwrap();
        assert_eq!(
            bcs::from_bytes::<Signature>(&bcs_bytes).unwrap(),
            original_sig
        );
        let json = serde_json::to_string(&original_sig).unwrap();
        assert_eq!(
            serde_json::from_str::<Signature>(&json).unwrap(),
            original_sig
        );
    }

    #[test]
    fn test_private_key_clone() {
        // Generate a random private key
        let mut rng = rand::thread_rng();
        let original_key = PrivateKey::generate(&mut rng);

        // Clone the private key
        let cloned_key = original_key.clone();

        // Assert the cloned key is equal to the original
        assert_eq!(
            original_key, cloned_key,
            "Cloned private key should be equal to the original"
        );

        // The clone signs for the same public key.
        let pk = PublicKey::from(&original_key);
        assert_eq!(pk, PublicKey::from(&cloned_key));
        let sig = cloned_key.sign_arbitrary_message(b"clone");
        assert!(sig.verify_arbitrary_msg(b"clone", &pk).is_ok());
    }

    #[test]
    fn test_signing_is_hedged() {
        // Unlike SLH-DSA in this crate, ML-DSA signing via AWS-LC is hedged (randomized): two
        // signatures on the same message differ, but both verify.
        let mut rng = rand::thread_rng();
        let key = PrivateKey::generate(&mut rng);
        let pk = PublicKey::from(&key);

        let message = b"test message for hedged signing";
        let signature1 = key.sign_arbitrary_message(message);
        let signature2 = key.sign_arbitrary_message(message);

        assert_ne!(
            signature1, signature2,
            "Hedged signing should produce different signatures for the same message"
        );
        assert!(signature1.verify_arbitrary_msg(message, &pk).is_ok());
        assert!(signature2.verify_arbitrary_msg(message, &pk).is_ok());
    }
}
