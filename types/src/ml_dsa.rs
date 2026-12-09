// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! ML-DSA-65 (FIPS 204) keys and signatures for transactions. EXPERIMENT ONLY.
//!
//! These types exist to measure the cost of post-quantum transaction signatures. Signing is
//! deterministic and uses the empty context string.

use anyhow::{anyhow, ensure, Result};
use aptos_crypto::{hash::CryptoHash, traits::signing_message};
use libcrux_ml_dsa::ml_dsa_65::{
    self, MLDSA65Signature, MLDSA65SigningKey, MLDSA65VerificationKey,
};
use serde::{
    de::{self, Deserializer},
    ser::Serializer,
    Deserialize, Serialize,
};
use std::{fmt, sync::Arc};

const PUBLIC_KEY_LENGTH: usize = 1952;
const SIGNATURE_LENGTH: usize = 3309;
const CONTEXT: &[u8] = b"";

fixed_bytes_type!(MlDsa65PublicKey, PUBLIC_KEY_LENGTH, "MlDsa65PublicKey");
fixed_bytes_type!(MlDsa65Signature, SIGNATURE_LENGTH, "MlDsa65Signature");

impl MlDsa65Signature {
    /// Verifies the signature on the signing message of `message`, as for other schemes.
    pub fn verify<T: Serialize + CryptoHash>(
        &self,
        message: &T,
        public_key: &MlDsa65PublicKey,
    ) -> Result<()> {
        self.verify_arbitrary_msg(&signing_message(message)?, public_key)
    }

    pub fn verify_arbitrary_msg(
        &self,
        message: &[u8],
        public_key: &MlDsa65PublicKey,
    ) -> Result<()> {
        let verification_key = MLDSA65VerificationKey::new(*public_key.0);
        let signature = MLDSA65Signature::new(*self.0);
        ml_dsa_65::verify(&verification_key, message, CONTEXT, &signature)
            .map_err(|_| anyhow!("invalid ML-DSA-65 signature"))
    }
}

/// A private key that signs transactions.
pub struct MlDsa65PrivateKey {
    key: MLDSA65SigningKey,
    public_key: MlDsa65PublicKey,
}

impl MlDsa65PrivateKey {
    /// Derives a key pair from a 32-byte seed.
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let key_pair = ml_dsa_65::generate_key_pair(*seed);
        Self {
            key: key_pair.signing_key,
            public_key: MlDsa65PublicKey(Arc::new(*key_pair.verification_key.as_ref())),
        }
    }

    pub fn public_key(&self) -> &MlDsa65PublicKey {
        &self.public_key
    }

    pub fn sign<T: Serialize + CryptoHash>(&self, message: &T) -> Result<MlDsa65Signature> {
        self.sign_arbitrary_message(&signing_message(message)?)
    }

    pub fn sign_arbitrary_message(&self, message: &[u8]) -> Result<MlDsa65Signature> {
        let signature = ml_dsa_65::sign(&self.key, message, CONTEXT, [0u8; 32])
            .map_err(|_| anyhow!("ML-DSA-65 signing failed"))?;
        Ok(MlDsa65Signature(Arc::new(*signature.as_ref())))
    }
}

impl fmt::Debug for MlDsa65PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "MlDsa65PrivateKey(<elided>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_crypto::test_utils::TestAptosCrypto;

    #[test]
    fn sign_verify_and_serde() {
        let private_key = MlDsa65PrivateKey::from_seed(&[4u8; 32]);
        let message = TestAptosCrypto("txn".to_string());
        let signature = private_key.sign(&message).unwrap();
        signature
            .verify(&message, private_key.public_key())
            .unwrap();
        assert!(signature
            .verify(
                &TestAptosCrypto("other".to_string()),
                private_key.public_key()
            )
            .is_err());
        let other_key = MlDsa65PrivateKey::from_seed(&[5u8; 32]);
        assert!(signature.verify(&message, other_key.public_key()).is_err());
        // Deterministic signing.
        assert_eq!(private_key.sign(&message).unwrap(), signature);

        let bytes = bcs::to_bytes(&signature).unwrap();
        assert_eq!(bytes.len(), MlDsa65Signature::LENGTH + 2);
        assert_eq!(
            bcs::from_bytes::<MlDsa65Signature>(&bytes).unwrap(),
            signature
        );
        let public_key = private_key.public_key().clone();
        let bytes = bcs::to_bytes(&public_key).unwrap();
        assert_eq!(bytes.len(), MlDsa65PublicKey::LENGTH + 2);
        assert_eq!(
            bcs::from_bytes::<MlDsa65PublicKey>(&bytes).unwrap(),
            public_key
        );
        let json = serde_json::to_string(&public_key).unwrap();
        assert_eq!(
            serde_json::from_str::<MlDsa65PublicKey>(&json).unwrap(),
            public_key
        );
        assert!(bcs::from_bytes::<MlDsa65Signature>(&bcs::to_bytes(&public_key).unwrap()).is_err());
    }
}
