// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! SLH-DSA-SHA2-128s consensus signatures. EXPERIMENT ONLY.
//!
//! The SLH-DSA key pair of a validator is derived from its BLS public key, which is public.
//! Anyone can derive the signing key of any validator, so these signatures give no
//! security. This keeps genesis, the staking module, and key storage unchanged while the
//! signing cost, verification cost, and message sizes are the real SLH-DSA-SHA2-128s ones.
//!
//! SLH-DSA has no aggregation. A certificate carries one signature per signer.

use aptos_crypto::{
    bls12381,
    hash::{CryptoHash, HashValue},
    slh_dsa_sha2_128s::{self, PRIVATE_KEY_LENGTH, SIGNATURE_LENGTH},
    traits::{signing_message, Signature as _, SigningKey as _},
    CryptoMaterialError,
};
use serde::{
    de::{self, Deserializer},
    ser::Serializer,
    Deserialize, Serialize,
};
use std::{fmt, sync::Arc};

const KEYGEN_DOMAIN: &[u8] = b"APTOS_PQ_CONSENSUS_SLH_DSA_EXPERIMENT_INSECURE_KEYGEN";
const SIGNATURE_NAME: &str = "SlhDsaSha2_128sConsensusSignature";

fn private_key(bls_public_key: &bls12381::PublicKey) -> slh_dsa_sha2_128s::PrivateKey {
    let mut seed = Vec::with_capacity(2 * HashValue::LENGTH);
    for index in 0u8..2 {
        let mut input = KEYGEN_DOMAIN.to_vec();
        input.push(index);
        input.extend_from_slice(&bls_public_key.to_bytes());
        seed.extend_from_slice(HashValue::sha3_256_of(&input).as_ref());
    }
    slh_dsa_sha2_128s::PrivateKey::try_from(&seed[..PRIVATE_KEY_LENGTH])
        .expect("48 bytes are a valid SLH-DSA-SHA2-128s private key")
}

pub struct SlhDsaSigningKey(slh_dsa_sha2_128s::PrivateKey);

impl SlhDsaSigningKey {
    pub fn derive(bls_public_key: &bls12381::PublicKey) -> Self {
        Self(private_key(bls_public_key))
    }

    /// Signing is deterministic: one key gives one signature for one message, like BLS.
    pub fn sign<T: Serialize + CryptoHash>(
        &self,
        message: &T,
    ) -> Result<SlhDsaSignature, CryptoMaterialError> {
        let signature = self.0.sign(message)?;
        SlhDsaSignature::try_from(signature.to_bytes().as_slice())
    }
}

impl fmt::Debug for SlhDsaSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "SlhDsaSigningKey(<elided>)")
    }
}

pub struct SlhDsaVerificationKey(slh_dsa_sha2_128s::PublicKey);

impl SlhDsaVerificationKey {
    /// Takes milliseconds (SLH-DSA key generation). Use
    /// `consensus_signature::pq_verification_key`, which caches the keys.
    pub fn derive(bls_public_key: &bls12381::PublicKey) -> Self {
        Self(slh_dsa_sha2_128s::PublicKey::from(&private_key(
            bls_public_key,
        )))
    }

    pub fn verify<T: Serialize + CryptoHash>(
        &self,
        message: &T,
        signature: &SlhDsaSignature,
    ) -> Result<(), CryptoMaterialError> {
        self.verify_signing_message(&signing_message(message)?, signature)
    }

    /// Verifies a signature on the output of `signing_message`. Use this to verify many
    /// signatures on one message without serializing the message again.
    pub fn verify_signing_message(
        &self,
        message_bytes: &[u8],
        signature: &SlhDsaSignature,
    ) -> Result<(), CryptoMaterialError> {
        let signature = slh_dsa_sha2_128s::Signature::try_from(&signature.0[..])?;
        signature
            .verify_arbitrary_msg(message_bytes, &self.0)
            .map_err(|_| CryptoMaterialError::ValidationError)
    }
}

impl fmt::Debug for SlhDsaVerificationKey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "SlhDsaVerificationKey(<elided>)")
    }
}

/// The SLH-DSA-SHA2-128s signature of one validator. A clone shares the signature bytes.
#[derive(Clone)]
pub struct SlhDsaSignature(Arc<[u8; SIGNATURE_LENGTH]>);

impl SlhDsaSignature {
    pub const LENGTH: usize = SIGNATURE_LENGTH;

    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.to_vec()
    }

    fn from_array(bytes: [u8; Self::LENGTH]) -> Self {
        Self(Arc::new(bytes))
    }

    /// Mirrors `LazyBlsSignature::from_signature`. SLH-DSA needs no lazy form.
    pub fn from_signature(signature: &Self) -> Self {
        signature.clone()
    }

    /// Mirrors `LazyBlsSignature::decompress`. SLH-DSA needs no lazy form.
    pub fn decompress(&self) -> Result<Self, CryptoMaterialError> {
        Ok(self.clone())
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn dummy_signature() -> Self {
        Self::from_array([0u8; Self::LENGTH])
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn from_raw_bytes_for_test(bytes: [u8; Self::LENGTH]) -> Self {
        Self::from_array(bytes)
    }
}

impl TryFrom<&[u8]> for SlhDsaSignature {
    type Error = CryptoMaterialError;

    fn try_from(bytes: &[u8]) -> Result<Self, CryptoMaterialError> {
        <[u8; Self::LENGTH]>::try_from(bytes)
            .map(Self::from_array)
            .map_err(|_| CryptoMaterialError::WrongLengthError)
    }
}

impl PartialEq for SlhDsaSignature {
    fn eq(&self, other: &Self) -> bool {
        self.0[..] == other.0[..]
    }
}

impl Eq for SlhDsaSignature {}

impl std::hash::Hash for SlhDsaSignature {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0[..].hash(state);
    }
}

// Shows a short prefix only. A full signature is 7,856 bytes.
impl fmt::Display for SlhDsaSignature {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "0x{}..", hex::encode(&self.0[..8]))
    }
}

impl fmt::Debug for SlhDsaSignature {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "SlhDsaSignature({})", self)
    }
}

impl Serialize for SlhDsaSignature {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            serializer.serialize_str(&format!("0x{}", hex::encode(&self.0[..])))
        } else {
            serializer
                .serialize_newtype_struct(SIGNATURE_NAME, serde_bytes::Bytes::new(&self.0[..]))
        }
    }
}

impl<'de> Deserialize<'de> for SlhDsaSignature {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        fn from_slice<E: de::Error>(bytes: &[u8]) -> Result<SlhDsaSignature, E> {
            SlhDsaSignature::try_from(bytes).map_err(|_| {
                E::custom(format!(
                    "invalid SLH-DSA-SHA2-128s signature length: {} (expected {})",
                    bytes.len(),
                    SlhDsaSignature::LENGTH
                ))
            })
        }

        if deserializer.is_human_readable() {
            let encoded = <String>::deserialize(deserializer)?;
            let stripped = encoded.strip_prefix("0x").unwrap_or(&encoded);
            from_slice(&hex::decode(stripped).map_err(de::Error::custom)?)
        } else {
            #[derive(Deserialize)]
            #[serde(rename = "SlhDsaSha2_128sConsensusSignature")]
            struct Value<'a>(&'a [u8]);

            from_slice(Value::deserialize(deserializer)?.0)
        }
    }
}

/// The signatures of a set of validators on a certificate, in ascending order of
/// validator index. This is the SLH-DSA replacement for a BLS aggregate signature.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SlhDsaMultiSignature(Vec<SlhDsaSignature>);

impl SlhDsaMultiSignature {
    pub fn new(signatures: Vec<SlhDsaSignature>) -> Self {
        Self(signatures)
    }

    pub fn signatures(&self) -> &[SlhDsaSignature] {
        &self.0
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.0
            .iter()
            .flat_map(|signature| signature.0.iter().copied())
            .collect()
    }

    /// Mirrors `LazyBlsSignature::from_signature`. SLH-DSA needs no lazy form.
    pub fn from_signature(signature: &Self) -> Self {
        signature.clone()
    }

    /// Mirrors `LazyBlsSignature::decompress`. SLH-DSA needs no lazy form.
    pub fn decompress(&self) -> Result<Self, CryptoMaterialError> {
        Ok(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_crypto::{test_utils::TestAptosCrypto, PrivateKey, Uniform};

    fn bls_public_key() -> bls12381::PublicKey {
        bls12381::PrivateKey::generate(&mut rand::thread_rng()).public_key()
    }

    #[test]
    fn sign_and_verify() {
        let bls_public_key = bls_public_key();
        let signing_key = SlhDsaSigningKey::derive(&bls_public_key);
        let verification_key = SlhDsaVerificationKey::derive(&bls_public_key);
        let message = TestAptosCrypto("hello".to_string());
        let signature = signing_key.sign(&message).unwrap();
        assert_eq!(signature.to_bytes().len(), SlhDsaSignature::LENGTH);
        verification_key.verify(&message, &signature).unwrap();
        // Deterministic signing.
        assert_eq!(signing_key.sign(&message).unwrap(), signature);

        let other_message = TestAptosCrypto("goodbye".to_string());
        assert!(verification_key.verify(&other_message, &signature).is_err());
        let other_key = SlhDsaVerificationKey::derive(&self::bls_public_key());
        assert!(other_key.verify(&message, &signature).is_err());
    }

    #[test]
    fn serde_round_trip() {
        let signing_key = SlhDsaSigningKey::derive(&bls_public_key());
        let signature = signing_key
            .sign(&TestAptosCrypto("hello".to_string()))
            .unwrap();
        let bcs_bytes = bcs::to_bytes(&signature).unwrap();
        // ULEB128 length prefix of 7,856 is two bytes.
        assert_eq!(bcs_bytes.len(), SlhDsaSignature::LENGTH + 2);
        assert_eq!(
            bcs::from_bytes::<SlhDsaSignature>(&bcs_bytes).unwrap(),
            signature
        );
        let json = serde_json::to_string(&signature).unwrap();
        assert_eq!(
            serde_json::from_str::<SlhDsaSignature>(&json).unwrap(),
            signature
        );

        let multi_signature = SlhDsaMultiSignature::new(vec![signature.clone(), signature]);
        let bcs_bytes = bcs::to_bytes(&multi_signature).unwrap();
        assert_eq!(
            bcs::from_bytes::<SlhDsaMultiSignature>(&bcs_bytes).unwrap(),
            multi_signature
        );
    }

    #[test]
    fn rejects_wrong_length() {
        let short = serde_bytes::ByteBuf::from(vec![0u8; SlhDsaSignature::LENGTH - 1]);
        let bytes = bcs::to_bytes(&short).unwrap();
        assert!(bcs::from_bytes::<SlhDsaSignature>(&bytes).is_err());
    }
}
