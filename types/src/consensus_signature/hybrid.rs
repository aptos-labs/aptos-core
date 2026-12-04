// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Hybrid BLS12-381 + FN-DSA-512 (Falcon-512) consensus signatures. EXPERIMENT ONLY.
//!
//! A validator signs each consensus message with both schemes, and a signature is valid
//! only if both parts verify. A certificate carries one BLS aggregate signature and one
//! Falcon signature per signer.
//!
//! The Falcon key pair is derived from the BLS public key (see [`super::falcon`]), so the
//! Falcon part gives no security. The signing cost, verification cost, and message sizes
//! are the real ones.

use super::falcon::FalconSignature;
use crate::lazy_bls::LazyBlsSignature;
use aptos_crypto::{bls12381, CryptoMaterialError};
use serde::{Deserialize, Serialize};
use std::fmt;

/// The signature of one validator: a BLS signature and a Falcon signature on one message.
///
/// The BLS part stays compressed until [`Self::decompress`] or [`Self::bls`] needs the
/// point, like `LazyBlsSignature`. This type is its own wire form.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HybridSignature {
    bls: LazyBlsSignature,
    falcon: FalconSignature,
}

impl HybridSignature {
    pub const LENGTH: usize = bls12381::Signature::LENGTH + FalconSignature::LENGTH;

    pub fn new(bls: &bls12381::Signature, falcon: FalconSignature) -> Self {
        Self {
            bls: LazyBlsSignature::from_signature(bls),
            falcon,
        }
    }

    /// Decompresses the BLS part. The point is cached.
    pub fn bls(&self) -> Result<bls12381::Signature, CryptoMaterialError> {
        self.bls.decompress()
    }

    pub fn falcon(&self) -> &FalconSignature {
        &self.falcon
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.bls.to_bytes().to_vec();
        bytes.extend_from_slice(&self.falcon.to_bytes());
        bytes
    }

    /// Mirrors `LazyBlsSignature::from_signature`.
    pub fn from_signature(signature: &Self) -> Self {
        signature.clone()
    }

    /// Mirrors `LazyBlsSignature::decompress`: decompresses the BLS point, so the returned
    /// signature carries it in its cache.
    pub fn decompress(&self) -> Result<Self, CryptoMaterialError> {
        self.bls.decompress()?;
        Ok(self.clone())
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn dummy_signature() -> Self {
        Self::new(
            &bls12381::Signature::dummy_signature(),
            FalconSignature::dummy_signature(),
        )
    }

    #[cfg(any(test, feature = "fuzzing"))]
    pub fn from_raw_bytes_for_test(bytes: [u8; Self::LENGTH]) -> Self {
        let (bls, falcon) = bytes.split_at(bls12381::Signature::LENGTH);
        Self {
            bls: LazyBlsSignature::from_raw_bytes_for_test(
                bls.try_into().expect("the BLS part has a fixed length"),
            ),
            falcon: FalconSignature::try_from(falcon).expect("the Falcon part has a fixed length"),
        }
    }
}

// Shows a short prefix of each part only. A full signature is 762 bytes.
impl fmt::Display for HybridSignature {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "bls:0x{}..,falcon:{}",
            hex::encode(&self.bls.to_bytes()[..8]),
            self.falcon
        )
    }
}

impl fmt::Debug for HybridSignature {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "HybridSignature({})", self)
    }
}

/// The signatures of a set of validators on a certificate: the aggregate of their BLS
/// signatures, and their Falcon signatures in ascending order of validator index.
///
/// The BLS part stays compressed until [`Self::bls`] needs the point. This type is its own
/// wire form.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HybridMultiSignature {
    bls: LazyBlsSignature,
    falcon: Vec<FalconSignature>,
}

impl HybridMultiSignature {
    pub fn new(bls: &bls12381::Signature, falcon: Vec<FalconSignature>) -> Self {
        Self {
            bls: LazyBlsSignature::from_signature(bls),
            falcon,
        }
    }

    /// Aggregates the BLS parts and keeps each Falcon part. `signatures` must be in
    /// ascending order of validator index. Like BLS aggregation, this verifies nothing.
    pub fn aggregate(signatures: Vec<HybridSignature>) -> anyhow::Result<Self> {
        let bls_signatures = signatures
            .iter()
            .map(HybridSignature::bls)
            .collect::<Result<Vec<_>, _>>()?;
        let bls = bls12381::Signature::aggregate(bls_signatures)?;
        Ok(Self::new(
            &bls,
            signatures
                .into_iter()
                .map(|signature| signature.falcon)
                .collect(),
        ))
    }

    /// Decompresses the BLS aggregate. The point is cached.
    pub fn bls(&self) -> Result<bls12381::Signature, CryptoMaterialError> {
        self.bls.decompress()
    }

    pub fn falcon_signatures(&self) -> &[FalconSignature] {
        &self.falcon
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = self.bls.to_bytes().to_vec();
        for signature in &self.falcon {
            bytes.extend_from_slice(&signature.to_bytes());
        }
        bytes
    }

    /// Mirrors `LazyBlsSignature::from_signature`.
    pub fn from_signature(signature: &Self) -> Self {
        signature.clone()
    }

    /// Mirrors `LazyBlsSignature::decompress`.
    pub fn decompress(&self) -> Result<Self, CryptoMaterialError> {
        self.bls.decompress()?;
        Ok(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consensus_signature::falcon::{FalconSigningKey, FalconVerificationKey};
    use aptos_crypto::{test_utils::TestAptosCrypto, PrivateKey, Signature, SigningKey, Uniform};

    fn sign(private_key: &bls12381::PrivateKey, message: &TestAptosCrypto) -> HybridSignature {
        HybridSignature::new(
            &private_key.sign(message).unwrap(),
            FalconSigningKey::derive(&private_key.public_key())
                .sign(message)
                .unwrap(),
        )
    }

    #[test]
    fn both_parts_verify() {
        let private_key = bls12381::PrivateKey::generate(&mut rand::thread_rng());
        let public_key = private_key.public_key();
        let message = TestAptosCrypto("hello".to_string());
        let signature = sign(&private_key, &message);
        assert_eq!(signature.to_bytes().len(), HybridSignature::LENGTH);
        signature
            .bls()
            .unwrap()
            .verify(&message, &public_key)
            .unwrap();
        FalconVerificationKey::derive(&public_key)
            .verify(&message, signature.falcon())
            .unwrap();
    }

    #[test]
    fn serde_round_trip() {
        let private_key = bls12381::PrivateKey::generate(&mut rand::thread_rng());
        let message = TestAptosCrypto("hello".to_string());
        let signature = sign(&private_key, &message);
        let bcs_bytes = bcs::to_bytes(&signature).unwrap();
        // Each part has a ULEB128 length prefix: 1 byte for 96, 2 bytes for 666.
        assert_eq!(bcs_bytes.len(), HybridSignature::LENGTH + 3);
        let decoded = bcs::from_bytes::<HybridSignature>(&bcs_bytes).unwrap();
        assert_eq!(decoded, signature);
        assert_eq!(decoded.decompress().unwrap(), signature);
        let json = serde_json::to_string(&signature).unwrap();
        assert_eq!(
            serde_json::from_str::<HybridSignature>(&json).unwrap(),
            signature
        );

        let multi_signature =
            HybridMultiSignature::aggregate(vec![signature.clone(), signature]).unwrap();
        assert_eq!(multi_signature.falcon_signatures().len(), 2);
        let bcs_bytes = bcs::to_bytes(&multi_signature).unwrap();
        assert_eq!(
            bcs::from_bytes::<HybridMultiSignature>(&bcs_bytes).unwrap(),
            multi_signature
        );
    }

    #[test]
    fn raw_bytes_split_into_both_parts() {
        let mut bytes = [0u8; HybridSignature::LENGTH];
        bytes[..bls12381::Signature::LENGTH].fill(0xFF);
        let signature = HybridSignature::from_raw_bytes_for_test(bytes);
        assert_eq!(signature.to_bytes(), bytes.to_vec());
        // 0xff.. is not a compressed G2 point.
        assert!(signature.decompress().is_err());
    }
}
