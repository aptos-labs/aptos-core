// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Algorithm-agile FIPS 203 ML-KEM cryptographic primitive for hybrid post-quantum networking.

use crate::{
    noise::AES_GCM_TAGLEN,
    traits::{self, CryptoMaterialError, ValidCryptoMaterial, ValidCryptoMaterialStringExt},
    x25519,
};
use aptos_crypto_derive::{SilentDebug, SilentDisplay};
use libcrux_ml_kem::{mlkem1024, mlkem768};
use rand::{CryptoRng, RngCore};
use serde::{de::Error as _, Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Length in bytes of a FIPS 203 ML-KEM key generation seed `(d, z)`.
pub const ML_KEM_SEED_LEN: usize = 64;

/// Length in bytes of an ML-KEM shared secret.
pub const ML_KEM_SHARED_SECRET_LEN: usize = 32;

/// Length in bytes of an ML-KEM-768 encapsulation (public) key.
pub const ML_KEM_768_PUBLIC_KEY_LEN: usize = 1184;

/// Length in bytes of an ML-KEM-768 ciphertext.
pub const ML_KEM_768_CIPHERTEXT_LEN: usize = 1088;

/// Length in bytes of an ML-KEM-1024 encapsulation (public) key.
pub const ML_KEM_1024_PUBLIC_KEY_LEN: usize = 1568;

/// Length in bytes of an ML-KEM-1024 ciphertext.
pub const ML_KEM_1024_CIPHERTEXT_LEN: usize = 1568;

/// Domain separator for [`compute_hybrid_key_id`].
const HYBRID_KEY_ID_DOMAIN: &[u8] = b"APTOS_PQ_KEY_ID_V1";

/// Length in bytes of the anti-replay timestamp payload in Noise handshakes.
const TIMESTAMP_PAYLOAD_LEN: usize = 8;

/// Length in bytes of an Aptos `PeerId` (`AccountAddress`).
const PEER_ID_LEN: usize = 32;

/// Algorithm-agile post-quantum Noise cipher suite registry.
#[repr(u16)]
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize,
)]
pub enum PqNoiseSuite {
    /// Hybrid X25519 + FIPS 203 ML-KEM-768, AES-256-GCM, SHA-256 (default).
    #[default]
    X25519MlKem768AesGcmSha256 = 0x0001,
    /// Hybrid X25519 + FIPS 203 ML-KEM-1024, AES-256-GCM, SHA-256 (CNSA 2.0).
    X25519MlKem1024AesGcmSha256 = 0x0002,
}

impl PqNoiseSuite {
    /// Parse a cipher suite from its wire `u16` identifier.
    pub const fn from_u16(id: u16) -> Option<Self> {
        match id {
            0x0001 => Some(Self::X25519MlKem768AesGcmSha256),
            0x0002 => Some(Self::X25519MlKem1024AesGcmSha256),
            _ => None,
        }
    }

    /// Return the wire `u16` identifier for this cipher suite.
    pub const fn as_u16(self) -> u16 {
        self as u16
    }

    /// Return the Noise `pqIK` protocol name hashed into initial `ck` and `h`.
    pub const fn protocol_name(self) -> &'static [u8] {
        match self {
            Self::X25519MlKem768AesGcmSha256 => b"Noise_pqIK_X25519MLKEM768_AESGCM_SHA256",
            Self::X25519MlKem1024AesGcmSha256 => b"Noise_pqIK_X25519MLKEM1024_AESGCM_SHA256",
        }
    }

    /// Return the exact ML-KEM encapsulation (public) key length in bytes.
    pub const fn public_key_len(self) -> usize {
        match self {
            Self::X25519MlKem768AesGcmSha256 => ML_KEM_768_PUBLIC_KEY_LEN,
            Self::X25519MlKem1024AesGcmSha256 => ML_KEM_1024_PUBLIC_KEY_LEN,
        }
    }

    /// Return the exact ML-KEM ciphertext length in bytes.
    pub const fn ciphertext_len(self) -> usize {
        match self {
            Self::X25519MlKem768AesGcmSha256 => ML_KEM_768_CIPHERTEXT_LEN,
            Self::X25519MlKem1024AesGcmSha256 => ML_KEM_1024_CIPHERTEXT_LEN,
        }
    }

    /// Return the exact expected client payload length (`initiator_peer_id || pqIK_msg1`).
    pub const fn expected_client_payload_len(self) -> usize {
        let pk_len = self.public_key_len();
        let ct_len = self.ciphertext_len();
        PEER_ID_LEN
            + x25519::PUBLIC_KEY_SIZE
            + pk_len
            + ct_len
            + (x25519::PUBLIC_KEY_SIZE + pk_len + AES_GCM_TAGLEN)
            + (TIMESTAMP_PAYLOAD_LEN + AES_GCM_TAGLEN)
    }

    /// Return the exact expected server response length (`pqIK_msg2`).
    pub const fn expected_server_response_len(self) -> usize {
        x25519::PUBLIC_KEY_SIZE + 2 * self.ciphertext_len() + AES_GCM_TAGLEN
    }
}

/// Shared secret produced by ML-KEM encapsulation or decapsulation.
#[derive(SilentDebug, SilentDisplay, ZeroizeOnDrop)]
pub struct PqSharedSecret([u8; ML_KEM_SHARED_SECRET_LEN]);

impl PqSharedSecret {
    /// Return the raw 32-byte shared secret.
    pub fn as_bytes(&self) -> &[u8; ML_KEM_SHARED_SECRET_LEN] {
        &self.0
    }
}

/// Ciphertext produced by ML-KEM encapsulation for a specific cipher suite.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct PqCiphertext {
    suite: PqNoiseSuite,
    bytes: Vec<u8>,
}

impl PqCiphertext {
    /// Construct and length-validate a ciphertext for the given suite.
    pub fn from_bytes(suite: PqNoiseSuite, bytes: &[u8]) -> Result<Self, CryptoMaterialError> {
        if bytes.len() != suite.ciphertext_len() {
            return Err(CryptoMaterialError::WrongLengthError);
        }
        Ok(Self {
            suite,
            bytes: bytes.to_vec(),
        })
    }

    /// Return the suite associated with this ciphertext.
    pub fn suite(&self) -> PqNoiseSuite {
        self.suite
    }

    /// Return the raw ciphertext bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

enum ExpandedDecapsKey {
    MlKem768(Box<mlkem768::MlKem768PrivateKey>),
    MlKem1024(Box<mlkem1024::MlKem1024PrivateKey>),
}

impl Drop for ExpandedDecapsKey {
    fn drop(&mut self) {
        match self {
            ExpandedDecapsKey::MlKem768(sk) => sk[0..].zeroize(),
            ExpandedDecapsKey::MlKem1024(sk) => sk[0..].zeroize(),
        }
    }
}

impl ZeroizeOnDrop for ExpandedDecapsKey {}

/// Expanded ML-KEM decapsulation key cached in memory for fast handshakes.
///
/// Stores the `libcrux-ml-kem` decapsulation key directly on the heap to avoid per-handshake
/// stack copies and clears the backing bytes on drop.
#[derive(SilentDebug, SilentDisplay)]
pub struct PqDecapsulationKey {
    suite: PqNoiseSuite,
    public_key: PqPublicKey,
    expanded_sk: ExpandedDecapsKey,
}

impl ZeroizeOnDrop for PqDecapsulationKey {}

impl PqDecapsulationKey {
    /// Return the suite associated with this decapsulation key.
    pub fn suite(&self) -> PqNoiseSuite {
        self.suite
    }

    /// Return the corresponding public encapsulation key.
    pub fn public_key(&self) -> &PqPublicKey {
        &self.public_key
    }

    /// Decapsulate a ciphertext using the cached expanded decapsulation key.
    pub fn decapsulate(&self, ct: &PqCiphertext) -> Result<PqSharedSecret, CryptoMaterialError> {
        if ct.suite != self.suite {
            return Err(CryptoMaterialError::DeserializationError);
        }
        match &self.expanded_sk {
            ExpandedDecapsKey::MlKem768(sk) => {
                let ct_arr: [u8; ML_KEM_768_CIPHERTEXT_LEN] = ct
                    .bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| CryptoMaterialError::WrongLengthError)?;
                let ct = mlkem768::MlKem768Ciphertext::from(ct_arr);
                let ss = mlkem768::decapsulate(sk, &ct);
                Ok(PqSharedSecret(ss))
            },
            ExpandedDecapsKey::MlKem1024(sk) => {
                let ct_arr: [u8; ML_KEM_1024_CIPHERTEXT_LEN] = ct
                    .bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| CryptoMaterialError::WrongLengthError)?;
                let ct = mlkem1024::MlKem1024Ciphertext::from(ct_arr);
                let ss = mlkem1024::decapsulate(sk, &ct);
                Ok(PqSharedSecret(ss))
            },
        }
    }
}

/// Compact 64-byte FIPS 203 seed representation of an ML-KEM private key.
#[derive(Clone, SilentDebug, SilentDisplay, ZeroizeOnDrop)]
pub struct PqPrivateKey {
    #[zeroize(skip)]
    suite: PqNoiseSuite,
    seed: [u8; ML_KEM_SEED_LEN],
}

impl PqPrivateKey {
    /// Generate a fresh ML-KEM private key for `suite` from a cryptographically secure RNG.
    pub fn generate<R: RngCore + CryptoRng>(suite: PqNoiseSuite, rng: &mut R) -> Self {
        let mut seed = [0u8; ML_KEM_SEED_LEN];
        rng.fill_bytes(&mut seed);
        Self { suite, seed }
    }

    /// Construct an ML-KEM private key deterministically from a 64-byte FIPS 203 seed `(d, z)`.
    pub fn from_seed(suite: PqNoiseSuite, seed: [u8; ML_KEM_SEED_LEN]) -> Self {
        Self { suite, seed }
    }

    /// Return the suite associated with this private key.
    pub fn suite(&self) -> PqNoiseSuite {
        self.suite
    }

    /// Derive the corresponding ML-KEM public encapsulation key.
    pub fn public_key(&self) -> PqPublicKey {
        self.decapsulation_key().public_key().clone()
    }

    /// Expand this seed into a cached [`PqDecapsulationKey`] for repeated handshakes.
    pub fn decapsulation_key(&self) -> PqDecapsulationKey {
        match self.suite {
            PqNoiseSuite::X25519MlKem768AesGcmSha256 => {
                let kp = mlkem768::generate_key_pair(self.seed);
                let (sk, pk) = kp.into_parts();
                PqDecapsulationKey {
                    suite: self.suite,
                    public_key: PqPublicKey {
                        suite: self.suite,
                        bytes: pk.as_slice().to_vec(),
                    },
                    expanded_sk: ExpandedDecapsKey::MlKem768(Box::new(sk)),
                }
            },
            PqNoiseSuite::X25519MlKem1024AesGcmSha256 => {
                let kp = mlkem1024::generate_key_pair(self.seed);
                let (sk, pk) = kp.into_parts();
                PqDecapsulationKey {
                    suite: self.suite,
                    public_key: PqPublicKey {
                        suite: self.suite,
                        bytes: pk.as_slice().to_vec(),
                    },
                    expanded_sk: ExpandedDecapsKey::MlKem1024(Box::new(sk)),
                }
            },
        }
    }

    /// Parse a human-readable PQ private key string in either canonical AIP-80 (`pq-priv-0x...`)
    /// or hyphenated suite format (`pq-priv-<suite_hex>-<seed_hex>`).
    pub fn parse_str(s: &str) -> Result<Self, CryptoMaterialError> {
        if let Some((suite_hex, seed_hex)) = s
            .strip_prefix(Self::AIP_80_PREFIX)
            .and_then(|rest| rest.split_once('-'))
        {
            let suite_id = u16::from_str_radix(suite_hex, 16)
                .map_err(|_| CryptoMaterialError::DeserializationError)?;
            let suite = PqNoiseSuite::from_u16(suite_id)
                .ok_or(CryptoMaterialError::DeserializationError)?;
            let mut seed_bytes =
                hex::decode(seed_hex).map_err(|_| CryptoMaterialError::DeserializationError)?;
            if seed_bytes.len() != ML_KEM_SEED_LEN {
                seed_bytes.zeroize();
                return Err(CryptoMaterialError::WrongLengthError);
            }
            let mut seed = [0u8; ML_KEM_SEED_LEN];
            seed.copy_from_slice(&seed_bytes);
            seed_bytes.zeroize();
            return Ok(Self { suite, seed });
        }
        Self::from_encoded_string(s)
    }

    /// Decapsulate an ML-KEM ciphertext into a 32-byte shared secret.
    pub fn decapsulate(&self, ct: &PqCiphertext) -> Result<PqSharedSecret, CryptoMaterialError> {
        self.decapsulation_key().decapsulate(ct)
    }
}

impl PartialEq for PqPrivateKey {
    fn eq(&self, other: &Self) -> bool {
        if self.suite != other.suite {
            return false;
        }
        let mut diff = 0u8;
        for (a, b) in self.seed.iter().zip(other.seed.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl Eq for PqPrivateKey {}

impl TryFrom<&[u8]> for PqPrivateKey {
    type Error = CryptoMaterialError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        if bytes.len() != 2 + ML_KEM_SEED_LEN {
            return Err(CryptoMaterialError::WrongLengthError);
        }
        let suite_id = u16::from_be_bytes([bytes[0], bytes[1]]);
        let suite =
            PqNoiseSuite::from_u16(suite_id).ok_or(CryptoMaterialError::DeserializationError)?;
        let mut seed = [0u8; ML_KEM_SEED_LEN];
        seed.copy_from_slice(&bytes[2..]);
        Ok(Self { suite, seed })
    }
}

impl Serialize for PqPrivateKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if serializer.is_human_readable() {
            let mut encoded = self.to_aip_80_string().map_err(serde::ser::Error::custom)?;
            let res = serializer.serialize_str(&encoded);
            encoded.zeroize();
            res
        } else {
            let mut raw = self.to_bytes();
            let res = serializer.serialize_bytes(&raw);
            raw.zeroize();
            res
        }
    }
}

impl<'de> Deserialize<'de> for PqPrivateKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            let mut s = String::deserialize(deserializer)?;
            let res = Self::parse_str(&s).map_err(D::Error::custom);
            s.zeroize();
            res
        } else {
            let mut raw: serde_bytes::ByteBuf = serde_bytes::ByteBuf::deserialize(deserializer)?;
            let res = Self::try_from(raw.as_slice()).map_err(D::Error::custom);
            raw.zeroize();
            res
        }
    }
}

impl traits::PrivateKey for PqPrivateKey {
    type PublicKeyMaterial = PqPublicKey;
}

impl traits::Uniform for PqPrivateKey {
    fn generate<R>(rng: &mut R) -> Self
    where
        R: RngCore + CryptoRng,
    {
        PqPrivateKey::generate(PqNoiseSuite::default(), rng)
    }
}

impl ValidCryptoMaterial for PqPrivateKey {
    const AIP_80_PREFIX: &'static str = "pq-priv-";

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + ML_KEM_SEED_LEN);
        out.extend_from_slice(&self.suite.as_u16().to_be_bytes());
        out.extend_from_slice(&self.seed);
        out
    }
}

/// Validated ML-KEM encapsulation (public) key tagged with its cipher suite.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PqPublicKey {
    suite: PqNoiseSuite,
    bytes: Vec<u8>,
}

impl PqPublicKey {
    /// Parse and validate an ML-KEM public key (length + FIPS 203 Section 7.2 modulus check).
    pub fn from_bytes(suite: PqNoiseSuite, bytes: &[u8]) -> Result<Self, CryptoMaterialError> {
        if bytes.len() != suite.public_key_len() {
            return Err(CryptoMaterialError::WrongLengthError);
        }
        let valid = match suite {
            PqNoiseSuite::X25519MlKem768AesGcmSha256 => {
                let arr: [u8; ML_KEM_768_PUBLIC_KEY_LEN] = bytes
                    .try_into()
                    .map_err(|_| CryptoMaterialError::WrongLengthError)?;
                let pk = mlkem768::MlKem768PublicKey::from(arr);
                mlkem768::validate_public_key(&pk)
            },
            PqNoiseSuite::X25519MlKem1024AesGcmSha256 => {
                let arr: [u8; ML_KEM_1024_PUBLIC_KEY_LEN] = bytes
                    .try_into()
                    .map_err(|_| CryptoMaterialError::WrongLengthError)?;
                let pk = mlkem1024::MlKem1024PublicKey::from(arr);
                mlkem1024::validate_public_key(&pk)
            },
        };
        if !valid {
            return Err(CryptoMaterialError::ValidationError);
        }
        Ok(Self {
            suite,
            bytes: bytes.to_vec(),
        })
    }

    /// Return the suite associated with this public key.
    pub fn suite(&self) -> PqNoiseSuite {
        self.suite
    }

    /// Return the raw encapsulation key bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Encapsulate a fresh shared secret to this public key.
    pub fn encapsulate<R: RngCore + CryptoRng>(
        &self,
        rng: &mut R,
    ) -> Result<(PqCiphertext, PqSharedSecret), CryptoMaterialError> {
        let mut randomness = [0u8; 32];
        rng.fill_bytes(&mut randomness);
        let result = match self.suite {
            PqNoiseSuite::X25519MlKem768AesGcmSha256 => {
                let arr: [u8; ML_KEM_768_PUBLIC_KEY_LEN] = self
                    .bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| CryptoMaterialError::WrongLengthError)?;
                let pk = mlkem768::MlKem768PublicKey::from(arr);
                let (ct, ss) = mlkem768::encapsulate(&pk, randomness);
                Ok((
                    PqCiphertext {
                        suite: self.suite,
                        bytes: ct.as_slice().to_vec(),
                    },
                    PqSharedSecret(ss),
                ))
            },
            PqNoiseSuite::X25519MlKem1024AesGcmSha256 => {
                let arr: [u8; ML_KEM_1024_PUBLIC_KEY_LEN] = self
                    .bytes
                    .as_slice()
                    .try_into()
                    .map_err(|_| CryptoMaterialError::WrongLengthError)?;
                let pk = mlkem1024::MlKem1024PublicKey::from(arr);
                let (ct, ss) = mlkem1024::encapsulate(&pk, randomness);
                Ok((
                    PqCiphertext {
                        suite: self.suite,
                        bytes: ct.as_slice().to_vec(),
                    },
                    PqSharedSecret(ss),
                ))
            },
        };
        randomness.zeroize();
        result
    }

    /// Parse a human-readable PQ public key string in either canonical AIP-80 (`pq-pub-0x...`)
    /// or hyphenated suite format (`pq-pub-<suite_hex>-<bytes_hex>`).
    pub fn parse_str(s: &str) -> Result<Self, CryptoMaterialError> {
        if let Some((suite_hex, key_hex)) = s
            .strip_prefix(Self::AIP_80_PREFIX)
            .and_then(|rest| rest.split_once('-'))
        {
            let suite_id = u16::from_str_radix(suite_hex, 16)
                .map_err(|_| CryptoMaterialError::DeserializationError)?;
            let suite = PqNoiseSuite::from_u16(suite_id)
                .ok_or(CryptoMaterialError::DeserializationError)?;
            let key_bytes =
                hex::decode(key_hex).map_err(|_| CryptoMaterialError::DeserializationError)?;
            return Self::from_bytes(suite, &key_bytes);
        }
        Self::from_encoded_string(s)
    }
}

impl From<&PqPrivateKey> for PqPublicKey {
    fn from(private_key: &PqPrivateKey) -> Self {
        private_key.public_key()
    }
}

impl TryFrom<&[u8]> for PqPublicKey {
    type Error = CryptoMaterialError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        if bytes.len() < 2 {
            return Err(CryptoMaterialError::WrongLengthError);
        }
        let suite_id = u16::from_be_bytes([bytes[0], bytes[1]]);
        let suite =
            PqNoiseSuite::from_u16(suite_id).ok_or(CryptoMaterialError::DeserializationError)?;
        Self::from_bytes(suite, &bytes[2..])
    }
}

impl Serialize for PqPublicKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if serializer.is_human_readable() {
            let encoded = self.to_aip_80_string().map_err(serde::ser::Error::custom)?;
            serializer.serialize_str(&encoded)
        } else {
            serializer.serialize_bytes(&self.to_bytes())
        }
    }
}

impl<'de> Deserialize<'de> for PqPublicKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            let s = String::deserialize(deserializer)?;
            Self::parse_str(&s).map_err(D::Error::custom)
        } else {
            let raw: serde_bytes::ByteBuf = serde_bytes::ByteBuf::deserialize(deserializer)?;
            Self::try_from(raw.as_slice()).map_err(D::Error::custom)
        }
    }
}

impl traits::PublicKey for PqPublicKey {
    type PrivateKeyMaterial = PqPrivateKey;
}

impl ValidCryptoMaterial for PqPublicKey {
    const AIP_80_PREFIX: &'static str = "pq-pub-";

    fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + self.bytes.len());
        out.extend_from_slice(&self.suite.as_u16().to_be_bytes());
        out.extend_from_slice(&self.bytes);
        out
    }
}

/// Compute the domain-separated 32-byte hybrid key identifier for a `(suite, x25519_pk, pq_pk)` tuple.
pub fn compute_hybrid_key_id(
    suite: PqNoiseSuite,
    x25519_pk: &x25519::PublicKey,
    pq_pk: &PqPublicKey,
) -> [u8; 32] {
    let mut hasher = Sha3_256::new();
    hasher.update(HYBRID_KEY_ID_DOMAIN);
    hasher.update(suite.as_u16().to_be_bytes());
    hasher.update(x25519_pk.as_slice());
    hasher.update(pq_pk.as_bytes());
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        test_utils::TEST_SEED,
        traits::{PrivateKey, PublicKey, ValidCryptoMaterialStringExt},
        Uniform,
    };
    use rand::{rngs::StdRng, SeedableRng};

    #[test]
    fn test_ml_kem_768_roundtrip_and_seed_determinism() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pk = sk.public_key();
        assert_eq!(pk.as_bytes().len(), 1184);

        // Seed serialization round-trip preserves identical public key and decapsulation.
        let bytes = bcs::to_bytes(&sk).unwrap();
        let sk2: PqPrivateKey = bcs::from_bytes(&bytes).unwrap();
        assert_eq!(sk2.public_key(), pk);

        let (ct, ss_enc) = pk.encapsulate(&mut rng).unwrap();
        assert_eq!(ct.as_bytes().len(), 1088);
        let ss_dec = sk2.decapsulate(&ct).unwrap();
        assert_eq!(ss_enc.as_bytes(), ss_dec.as_bytes());
    }

    #[test]
    fn test_ml_kem_1024_roundtrip() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
        let pk = sk.public_key();
        assert_eq!(pk.as_bytes().len(), 1568);

        let (ct, ss_enc) = pk.encapsulate(&mut rng).unwrap();
        assert_eq!(ct.as_bytes().len(), 1568);
        let ss_dec = sk.decapsulate(&ct).unwrap();
        assert_eq!(ss_enc.as_bytes(), ss_dec.as_bytes());
    }

    #[test]
    fn test_implicit_rejection_on_tampered_ciphertext() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pk = sk.public_key();
        let (mut ct_bytes, ss_enc) = {
            let (ct, ss) = pk.encapsulate(&mut rng).unwrap();
            (ct.as_bytes().to_vec(), ss)
        };
        ct_bytes[0] ^= 0x01;
        let bad_ct = PqCiphertext::from_bytes(pk.suite(), &ct_bytes).unwrap();
        let ss_dec = sk.decapsulate(&bad_ct).unwrap();
        assert_ne!(ss_enc.as_bytes(), ss_dec.as_bytes());
    }

    /// An RNG that returns fixed bytes, to make encapsulation deterministic.
    struct FixedRng(Vec<u8>);

    impl RngCore for FixedRng {
        fn next_u32(&mut self) -> u32 {
            unimplemented!("only fill_bytes is supported")
        }

        fn next_u64(&mut self) -> u64 {
            unimplemented!("only fill_bytes is supported")
        }

        fn fill_bytes(&mut self, dest: &mut [u8]) {
            dest.copy_from_slice(&self.0);
        }

        fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand::Error> {
            self.fill_bytes(dest);
            Ok(())
        }
    }

    impl CryptoRng for FixedRng {}

    /// Checks key generation, encapsulation and decapsulation (including implicit rejection)
    /// against a subset of the NIST ACVP vectors for FIPS 203.
    #[test]
    fn test_nist_known_answers() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../test_vectors/ml_kem_nist_acvp.json")).unwrap();
        let bytes = |value: &serde_json::Value| hex::decode(value.as_str().unwrap()).unwrap();

        for (name, suite) in [
            ("ML-KEM-768", PqNoiseSuite::X25519MlKem768AesGcmSha256),
            ("ML-KEM-1024", PqNoiseSuite::X25519MlKem1024AesGcmSha256),
        ] {
            let vector = &vectors["suites"][name];

            // Key generation from the (d, z) seed
            let keygen = &vector["keygen"];
            let seed: [u8; ML_KEM_SEED_LEN] = [bytes(&keygen["d"]), bytes(&keygen["z"])]
                .concat()
                .try_into()
                .unwrap();
            let key = PqPrivateKey::from_seed(suite, seed).decapsulation_key();
            assert_eq!(key.public_key().as_bytes(), bytes(&keygen["ek"]));
            let expanded_sk = match &key.expanded_sk {
                ExpandedDecapsKey::MlKem768(sk) => sk.as_slice().to_vec(),
                ExpandedDecapsKey::MlKem1024(sk) => sk.as_slice().to_vec(),
            };
            assert_eq!(expanded_sk, bytes(&keygen["dk"]));

            // Encapsulation with fixed randomness
            let encap = &vector["encap"];
            let public_key = PqPublicKey::from_bytes(suite, &bytes(&encap["ek"])).unwrap();
            let (ct, ss) = public_key
                .encapsulate(&mut FixedRng(bytes(&encap["m"])))
                .unwrap();
            assert_eq!(ct.as_bytes(), bytes(&encap["c"]));
            assert_eq!(ss.as_bytes().to_vec(), bytes(&encap["k"]));

            // Decapsulation of valid and modified ciphertexts
            let dk = bytes(&vector["decap_dk"]);
            let expanded_sk = match suite {
                PqNoiseSuite::X25519MlKem768AesGcmSha256 => ExpandedDecapsKey::MlKem768(Box::new(
                    mlkem768::MlKem768PrivateKey::try_from(dk.as_slice()).unwrap(),
                )),
                PqNoiseSuite::X25519MlKem1024AesGcmSha256 => ExpandedDecapsKey::MlKem1024(
                    Box::new(mlkem1024::MlKem1024PrivateKey::try_from(dk.as_slice()).unwrap()),
                ),
            };
            let key = PqDecapsulationKey {
                suite,
                public_key, // Not used for decapsulation
                expanded_sk,
            };
            let decap_vectors = vector["decap"].as_array().unwrap();
            assert_eq!(decap_vectors.len(), 2);
            for decap in decap_vectors {
                let ct = PqCiphertext::from_bytes(suite, &bytes(&decap["c"])).unwrap();
                let ss = key.decapsulate(&ct).unwrap();
                assert_eq!(
                    ss.as_bytes().to_vec(),
                    bytes(&decap["k"]),
                    "{}",
                    decap["reason"]
                );
            }
        }
    }

    #[test]
    fn test_suite_mismatch_length_and_modulus_validation() {
        let err = PqPublicKey::from_bytes(PqNoiseSuite::X25519MlKem768AesGcmSha256, &[0u8; 32]);
        assert!(err.is_err());

        // FIPS 203 Section 7.2 modulus check: all-0xFF coefficients (>= q=3329) must be rejected.
        let invalid_mod_768 =
            PqPublicKey::from_bytes(PqNoiseSuite::X25519MlKem768AesGcmSha256, &[0xFFu8; 1184]);
        assert!(invalid_mod_768.is_err());

        let invalid_mod_1024 =
            PqPublicKey::from_bytes(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &[0xFFu8; 1568]);
        assert!(invalid_mod_1024.is_err());

        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk768 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let sk1024 = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &mut rng);
        let (ct1024, _) = sk1024.public_key().encapsulate(&mut rng).unwrap();
        assert!(sk768.decapsulate(&ct1024).is_err());
    }

    #[test]
    fn test_hybrid_key_id_domain_separation() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let x_pk = x25519::PrivateKey::generate(&mut rng).public_key();
        let pq_pk =
            PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng).public_key();
        let id1 = compute_hybrid_key_id(pq_pk.suite(), &x_pk, &pq_pk);
        let id2 = compute_hybrid_key_id(pq_pk.suite(), &x_pk, &pq_pk);
        assert_eq!(id1, id2);
        assert_ne!(&id1, x_pk.as_slice());

        // Different suite tag changes the key ID even for the same public key bytes.
        let id_other_suite =
            compute_hybrid_key_id(PqNoiseSuite::X25519MlKem1024AesGcmSha256, &x_pk, &pq_pk);
        assert_ne!(id1, id_other_suite);
    }

    #[test]
    fn test_pq_noise_suite_metadata() {
        let s768 = PqNoiseSuite::X25519MlKem768AesGcmSha256;
        assert_eq!(PqNoiseSuite::from_u16(1), Some(s768));
        assert_eq!(s768.as_u16(), 1);
        assert_eq!(
            s768.protocol_name(),
            b"Noise_pqIK_X25519MLKEM768_AESGCM_SHA256"
        );
        assert_eq!(s768.public_key_len(), 1184);
        assert_eq!(s768.ciphertext_len(), 1088);
        assert_eq!(s768.expected_client_payload_len(), 3592);
        assert_eq!(s768.expected_server_response_len(), 2224);

        let s1024 = PqNoiseSuite::X25519MlKem1024AesGcmSha256;
        assert_eq!(PqNoiseSuite::from_u16(2), Some(s1024));
        assert_eq!(s1024.as_u16(), 2);
        assert_eq!(
            s1024.protocol_name(),
            b"Noise_pqIK_X25519MLKEM1024_AESGCM_SHA256"
        );
        assert_eq!(s1024.public_key_len(), 1568);
        assert_eq!(s1024.ciphertext_len(), 1568);
        assert_eq!(s1024.expected_client_payload_len(), 4840);
        assert_eq!(s1024.expected_server_response_len(), 3184);

        assert_eq!(PqNoiseSuite::from_u16(0), None);
        assert_eq!(PqNoiseSuite::from_u16(3), None);
        assert_eq!(PqNoiseSuite::from_u16(u16::MAX), None);
    }

    #[test]
    fn test_deterministic_seed_expansion_and_decapsulation_key_caching() {
        let seed: [u8; 64] = core::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));

        for suite in [
            PqNoiseSuite::X25519MlKem768AesGcmSha256,
            PqNoiseSuite::X25519MlKem1024AesGcmSha256,
        ] {
            let sk_a = PqPrivateKey::from_seed(suite, seed);
            let sk_b = PqPrivateKey::from_seed(suite, seed);
            assert_eq!(sk_a, sk_b);
            assert_eq!(sk_a.suite(), suite);
            assert_eq!(sk_a.public_key(), sk_b.public_key());

            let dk = sk_a.decapsulation_key();
            assert_eq!(dk.suite(), suite);
            assert_eq!(dk.public_key(), &sk_a.public_key());

            let mut rng = StdRng::from_seed(TEST_SEED);
            let (ct, ss_enc) = dk.public_key().encapsulate(&mut rng).unwrap();
            let ss_from_dk = dk.decapsulate(&ct).unwrap();
            let ss_from_sk = sk_b.decapsulate(&ct).unwrap();
            assert_eq!(ss_enc.as_bytes(), ss_from_dk.as_bytes());
            assert_eq!(ss_enc.as_bytes(), ss_from_sk.as_bytes());

            // Implicit rejection on tampered ciphertext also works via cached decapsulation key.
            let mut tampered = ct.as_bytes().to_vec();
            tampered[17] ^= 0x80;
            let bad_ct = PqCiphertext::from_bytes(suite, &tampered).unwrap();
            let ss_bad_dk = dk.decapsulate(&bad_ct).unwrap();
            let ss_bad_sk = sk_b.decapsulate(&bad_ct).unwrap();
            assert_ne!(ss_enc.as_bytes(), ss_bad_dk.as_bytes());
            assert_eq!(ss_bad_dk.as_bytes(), ss_bad_sk.as_bytes());
        }
    }

    #[test]
    fn test_human_readable_bcs_and_config_key_traits() {
        let mut rng = StdRng::from_seed(TEST_SEED);
        let sk = PqPrivateKey::generate(PqNoiseSuite::X25519MlKem768AesGcmSha256, &mut rng);
        let pk = sk.public_key();

        // Human-readable JSON encoding uses canonical AIP-80 (`pq-priv-0x...` / `pq-pub-0x...`).
        let sk_json = serde_json::to_string(&sk).unwrap();
        assert!(sk_json.starts_with("\"pq-priv-0x0001"));
        let sk_decoded: PqPrivateKey = serde_json::from_str(&sk_json).unwrap();
        assert_eq!(sk, sk_decoded);

        let pk_json = serde_json::to_string(&pk).unwrap();
        assert!(pk_json.starts_with("\"pq-pub-0x0001"));
        let pk_decoded: PqPublicKey = serde_json::from_str(&pk_json).unwrap();
        assert_eq!(pk, pk_decoded);

        // Hyphenated `pq-pub-<suite_hex>-<hex>` legacy form is also accepted by `parse_str` & Deserialize.
        let hyphen_pk = format!("pq-pub-0001-{}", hex::encode(pk.as_bytes()));
        assert_eq!(PqPublicKey::parse_str(&hyphen_pk).unwrap(), pk);
        let pk_from_hyphen: PqPublicKey =
            serde_json::from_str(&format!("\"{}\"", hyphen_pk)).unwrap();
        assert_eq!(pk_from_hyphen, pk);

        // AIP-80 / ValidCryptoMaterialStringExt round-trips.
        let sk_aip80 = sk.to_aip_80_string().unwrap();
        assert!(sk_aip80.starts_with("pq-priv-0x"));
        assert_eq!(PqPrivateKey::from_encoded_string(&sk_aip80).unwrap(), sk);
        assert_eq!(PqPrivateKey::parse_str(&sk_aip80).unwrap(), sk);

        let pk_aip80 = pk.to_aip_80_string().unwrap();
        assert!(pk_aip80.starts_with("pq-pub-0x"));
        assert_eq!(PqPublicKey::from_encoded_string(&pk_aip80).unwrap(), pk);
        assert_eq!(PqPublicKey::parse_str(&pk_aip80).unwrap(), pk);

        // BCS round-trip for public key and rejection of invalid modulus during BCS deserialization.
        let pk_bcs = bcs::to_bytes(&pk).unwrap();
        let pk_bcs_decoded: PqPublicKey = bcs::from_bytes(&pk_bcs).unwrap();
        assert_eq!(pk, pk_bcs_decoded);

        let mut invalid_bcs_payload = Vec::with_capacity(2 + 1184);
        invalid_bcs_payload.extend_from_slice(&1u16.to_be_bytes());
        invalid_bcs_payload.extend_from_slice(&[0xFFu8; 1184]);
        let invalid_bcs = bcs::to_bytes(&serde_bytes::Bytes::new(&invalid_bcs_payload)).unwrap();
        assert!(bcs::from_bytes::<PqPublicKey>(&invalid_bcs).is_err());

        // Verify Aptos crypto trait bounds needed by ConfigKey<PqPrivateKey>.
        fn assert_config_key_bounds<T>()
        where
            T: PrivateKey
                + ValidCryptoMaterial
                + Uniform
                + Serialize
                + serde::de::DeserializeOwned
                + PartialEq
                + Eq
                + Clone,
            T::PublicKeyMaterial: PublicKey + ValidCryptoMaterial + Serialize + Eq,
        {
        }
        assert_config_key_bounds::<PqPrivateKey>();
        let sk_uniform = <PqPrivateKey as Uniform>::generate(&mut rng);
        assert_eq!(sk_uniform.suite(), PqNoiseSuite::X25519MlKem768AesGcmSha256);
        assert_eq!(PrivateKey::public_key(&sk), pk);

        // SilentDebug / SilentDisplay never expose key material.
        assert!(format!("{:?}", sk).contains("elided secret"));
        assert!(format!("{}", sk).contains("elided secret"));
        let dk = sk.decapsulation_key();
        assert!(format!("{:?}", dk).contains("elided secret"));
        assert!(format!("{}", dk).contains("elided secret"));
        let (_, ss) = pk.encapsulate(&mut rng).unwrap();
        assert!(format!("{:?}", ss).contains("elided secret"));
        assert!(format!("{}", ss).contains("elided secret"));
    }
}
