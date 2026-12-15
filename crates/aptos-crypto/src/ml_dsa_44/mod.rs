// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE
//! This module provides an API for the ML-DSA (CRYSTALS-Dilithium) signature scheme using the
//! ML-DSA-44 parameter set, as described in [FIPS-204](https://csrc.nist.gov/pubs/fips/204/final).
//!
//! ML-DSA is a module-lattice-based signature scheme that provides post-quantum security
//! (NIST security category 2 for ML-DSA-44).
//!
//! The implementation is backed by an unmodified copy of
//! [mldsa-native](https://github.com/pq-code-package/mldsa-native) compiled as portable C (no
//! assembly backends, no runtime CPU dispatch), through the thin
//! [`aptos-mldsa-native`](https://github.com/aptos-labs/aptos-mldsa-native) wrapper crate, which
//! vendors it and is pinned to a commit in the workspace `Cargo.toml`.
//! Verification keeps all temporaries on the stack (about 30 KB at peak) and never allocates, so
//! its verdict depends only on its inputs.
//!
//! Notes on the encoding and the signing procedure:
//!  - The private key is the 32-byte FIPS 204 seed `ξ` from which the key pair is derived
//!    (`ML-DSA.KeyGen_internal`). The 2,560-byte expanded signing key is never serialized.
//!  - The public key and the signature are the raw FIPS 204 encodings (`pkEncode`, `sigEncode`).
//!  - Signing and verification use *pure* ML-DSA (not HashML-DSA) with an *empty* context string,
//!    over the same Aptos signing message (`CryptoHasher` seed || BCS bytes) the other schemes use.
//!  - Signing is *randomized*: every signature mixes in 32 fresh bytes `rnd` from the OS RNG, so
//!    signing the same message twice yields different, equally valid, signatures. This is FIPS
//!    204's default; its §3.4 calls it the "hedged" variant.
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

// The encodings are the ones `aptos-mldsa-native` (FIPS 204) produces and consumes.
static_assertions::const_assert_eq!(PRIVATE_KEY_LENGTH, aptos_mldsa_native::SEED_BYTES);
static_assertions::const_assert_eq!(PUBLIC_KEY_LENGTH, aptos_mldsa_native::PUBLIC_KEY_BYTES);
static_assertions::const_assert_eq!(SIGNATURE_LENGTH, aptos_mldsa_native::SIGNATURE_BYTES);

mod private_key;
mod public_key;
mod signature;

#[cfg(any(test, feature = "fuzzing"))]
pub use private_key::keypair_strategy;
pub use private_key::PrivateKey;
pub use public_key::PublicKey;
pub use signature::Signature;
