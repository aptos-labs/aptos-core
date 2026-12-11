// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE
//! This module provides an API for the ML-DSA (CRYSTALS-Dilithium) signature scheme using the
//! ML-DSA-44 parameter set, as described in [FIPS-204](https://csrc.nist.gov/pubs/fips/204/final).
//!
//! ML-DSA is a module-lattice-based signature scheme that provides post-quantum security
//! (NIST security category 2 for ML-DSA-44).
//!
//! The implementation is backed by [`aws-lc-rs`](https://crates.io/crates/aws-lc-rs) (AWS-LC).
//!
//! Notes on the encoding and the signing procedure:
//!  - The private key is the 32-byte FIPS 204 seed `ξ` from which the key pair is derived
//!    (`ML-DSA.KeyGen_internal`). The 2,560-byte expanded signing key is never serialized.
//!  - The public key and the signature are the raw FIPS 204 encodings (`pkEncode`, `sigEncode`).
//!  - Signing and verification use *pure* ML-DSA (not HashML-DSA) with an *empty* context string,
//!    over the same Aptos signing message (`CryptoHasher` seed || BCS bytes) the other schemes use.
//!  - Signing is *hedged*: AWS-LC mixes fresh randomness into every signature (FIPS 204's default
//!    variant), so signing the same message twice yields different, equally valid, signatures.
//!
//! # Examples
//!
//! ```
//! use aptos_crypto_derive::{CryptoHasher, BCSCryptoHash};
//! use aptos_crypto::{
//!     ml_dsa_44::*,
//!     traits::{Signature, SigningKey, Uniform},
//!     test_utils::KeyPair
//! };
//! use rand::{rngs::StdRng, SeedableRng};
//! use rand::rngs::OsRng;
//! use serde::{Serialize, Deserialize};
//!
//! #[derive(Serialize, Deserialize, CryptoHasher, BCSCryptoHash)]
//! pub struct TestCryptoDocTest(String);
//! let message = TestCryptoDocTest("Test message".to_string());
//!
//! let mut rng = OsRng;
//! let kp = KeyPair::<PrivateKey, PublicKey>::generate(&mut rng);
//!
//! let signature = kp.private_key.sign(&message).unwrap();
//! assert!(signature.verify(&message, &kp.public_key).is_ok());
//! ```

/// The length in bytes of the ML-DSA-44 PrivateKey: the 32-byte FIPS 204 key-generation seed `ξ`.
pub const PRIVATE_KEY_LENGTH: usize = 32;
/// The length in bytes of the ML-DSA-44 PublicKey: `pkEncode(ρ, t1)` = 32 + 4 * 320 bytes.
pub const PUBLIC_KEY_LENGTH: usize = 1_312;
/// The length in bytes of the ML-DSA-44 Signature: `sigEncode(c̃, z, h)` = 32 + 4 * 576 + (80 + 4).
pub const SIGNATURE_LENGTH: usize = 2_420;

pub mod ml_dsa_keys;
pub mod ml_dsa_sigs;

#[cfg(any(test, feature = "fuzzing"))]
pub use ml_dsa_keys::keypair_strategy;
pub use ml_dsa_keys::{PrivateKey, PublicKey};
pub use ml_dsa_sigs::Signature;
