// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Deterministic ML-DSA-44 signing with mldsa-native, for stable vector signatures.

use super::keys::{ml_dsa_key, ml_dsa_seed};
use aptos_crypto::{hash::CryptoHash, ml_dsa_44, signing_message};
use aptos_mldsa_native as mldsa;
use serde::Serialize;

/// FIPS 204 pure ML-DSA-44, empty context, deterministic (`rnd = 0^32`), computed with
/// mldsa-native over the Aptos signing message of `message`. Must verify under
/// `aptos_crypto::ml_dsa_44`.
pub(super) fn ml_dsa_sign_deterministic<T: CryptoHash + Serialize>(
    message: &T,
) -> ml_dsa_44::Signature {
    let msg = signing_message(message).unwrap();
    let mut pk = [0u8; mldsa::PUBLIC_KEY_BYTES];
    let mut sk = [0u8; mldsa::SECRET_KEY_BYTES];
    mldsa::keypair_from_seed(&ml_dsa_seed(), &mut pk, &mut sk).expect("ML-DSA-44 key generation");
    assert_eq!(
        pk.as_slice(),
        ml_dsa_44::PublicKey::from(&ml_dsa_key())
            .to_bytes()
            .as_slice(),
        "mldsa-native and aptos-crypto must derive the same public key from the seed"
    );
    let mut sig = [0u8; mldsa::SIGNATURE_BYTES];
    mldsa::sign(&mut sig, &msg, b"", &[0u8; mldsa::RND_BYTES], &sk).expect("ML-DSA-44 signing");
    ml_dsa_44::Signature::try_from(sig.as_slice()).expect("2,420-byte signature")
}
