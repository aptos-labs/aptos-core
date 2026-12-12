// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The ML-DSA-44 signature, its verification and trait impls.

use super::SIGNATURE_LENGTH;
use crate::{
    hash::CryptoHash,
    ml_dsa_44::{PrivateKey, PublicKey},
    traits::{Signature as SignatureTrait, *},
};
use anyhow::{anyhow, Result};
use aptos_crypto_derive::{key_name, DeserializeKey, SerializeKey};
use aptos_mldsa_native as mldsa;
use core::convert::TryFrom;
use serde::Serialize;
use std::fmt;

/// A ML-DSA-44 signature: the raw 2,420-byte FIPS 204 `sigEncode(c̃, z, h)`.
///
/// Deserialization only checks the length; the structural checks on the encoding (the hint
/// encoding `HintBitUnpack`, which is what makes the encoding canonical, and the `‖z‖∞` bound)
/// are part of FIPS 204 verification and are enforced by `verify`.
/// NOTE: The max size on this struct is enforced in its `TryFrom<u8>` trait implementation.
#[derive(DeserializeKey, Clone, SerializeKey, PartialEq, Eq)]
#[key_name("MlDsa44_Signature")]
pub struct Signature(pub(crate) Box<[u8; SIGNATURE_LENGTH]>);

impl Signature {
    /// The length of the Signature
    pub const LENGTH: usize = SIGNATURE_LENGTH;

    /// Serialize a Signature
    pub fn to_bytes(&self) -> Vec<u8> {
        self.0.to_vec()
    }

    /// Deserialize a Signature, without validation beyond the length check.
    pub fn from_bytes_unchecked(
        bytes: &[u8],
    ) -> std::result::Result<Signature, CryptoMaterialError> {
        let bytes: [u8; SIGNATURE_LENGTH] = bytes
            .try_into()
            .map_err(|_| CryptoMaterialError::WrongLengthError)?;
        Ok(Signature(Box::new(bytes)))
    }

    /// return a dummy signature of all ones (for test only)
    #[cfg(any(test, feature = "fuzzing"))]
    pub fn dummy_signature() -> Self {
        // Create a dummy signature with ones - this is only for testing
        let bytes = vec![1u8; SIGNATURE_LENGTH];
        Self::from_bytes_unchecked(&bytes).unwrap()
    }
}

impl SignatureTrait for Signature {
    type SigningKeyMaterial = PrivateKey;
    type VerifyingKeyMaterial = PublicKey;

    /// Verifies that the provided signature is valid for the provided message.
    fn verify<T: CryptoHash + Serialize>(&self, message: &T, public_key: &PublicKey) -> Result<()> {
        Self::verify_arbitrary_msg(self, &signing_message(message)?, public_key)
    }

    /// Checks that `self` is valid for an arbitrary &[u8] `message` using `public_key`.
    /// Outside of this crate, this particular function should only be used for native signature
    /// verification in Move.
    ///
    /// Pure ML-DSA-44 verification (FIPS 204, Algorithm 3) with an empty context string.
    ///
    /// Runs entirely on the stack (no allocation), so the verdict depends only on the inputs;
    /// every rejection reported by mldsa-native is a genuine one (see `aptos-mldsa-native`).
    fn verify_arbitrary_msg(&self, message: &[u8], public_key: &PublicKey) -> Result<()> {
        mldsa::verify(&self.0, message, &[], public_key.as_bytes())
            .map_err(|_| anyhow!("ML-DSA-44 signature verification failed"))
    }

    fn to_bytes(&self) -> Vec<u8> {
        self.to_bytes()
    }
}

impl Length for Signature {
    fn length(&self) -> usize {
        SIGNATURE_LENGTH
    }
}

impl ValidCryptoMaterial for Signature {
    const AIP_80_PREFIX: &'static str = "ml-dsa-44-sig-";

    fn to_bytes(&self) -> Vec<u8> {
        self.to_bytes()
    }
}

impl std::hash::Hash for Signature {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write(self.0.as_slice());
    }
}

impl TryFrom<&[u8]> for Signature {
    type Error = CryptoMaterialError;

    fn try_from(bytes: &[u8]) -> std::result::Result<Signature, CryptoMaterialError> {
        Signature::from_bytes_unchecked(bytes)
    }
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", hex::encode(self.0.as_slice()))
    }
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ml_dsa_44::Signature({})", self)
    }
}
