// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The keys of the vectors and the addresses they authenticate.

use crate::transaction::authenticator::{AnyPublicKey, AuthenticationKey, MultiKey};
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    ml_dsa_44,
};
use move_core_types::account_address::AccountAddress;

/// Same seed as `seed_vector` in aptos-crypto's `ml_dsa_44_vectors.json`.
pub(super) fn ml_dsa_seed() -> [u8; ml_dsa_44::PRIVATE_KEY_LENGTH] {
    core::array::from_fn(|i| i as u8)
}

pub(super) fn ml_dsa_key() -> ml_dsa_44::PrivateKey {
    ml_dsa_44::PrivateKey::try_from(ml_dsa_seed().as_slice()).expect("valid 32-byte seed")
}

pub(super) fn ml_dsa_any_public_key() -> AnyPublicKey {
    AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from(&ml_dsa_key()))
}

pub(super) fn ml_dsa_address() -> AccountAddress {
    AuthenticationKey::any_key(ml_dsa_any_public_key()).account_address()
}

/// Same Ed25519 key as the SLH-DSA-SHA2-128s signed-transaction vectors.
pub(super) fn ed25519_key() -> Ed25519PrivateKey {
    let seed: Vec<u8> = (0x40u8..0x60).collect();
    Ed25519PrivateKey::try_from(seed.as_slice()).expect("valid 32-byte seed")
}

pub(super) fn ed25519_address() -> AccountAddress {
    AuthenticationKey::ed25519(&Ed25519PublicKey::from(&ed25519_key())).account_address()
}

/// 2-of-2 MultiKey [Ed25519 (index 0), ML-DSA-44 (index 1)].
pub(super) fn ed25519_and_ml_dsa_multi_key() -> MultiKey {
    let ed_pk = Ed25519PublicKey::from(&ed25519_key());
    MultiKey::new(
        vec![AnyPublicKey::ed25519(ed_pk), ml_dsa_any_public_key()],
        2,
    )
    .unwrap()
}
