// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! ML-DSA-44 public keys: deserialization and serialization round trips.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey, PUBLIC_KEY_LENGTH},
    traits::{CryptoMaterialError, Uniform},
};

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
fn test_public_key_serialization_round_trip() {
    let sk = PrivateKey::generate(&mut rand::thread_rng());
    let original_pk = PublicKey::from(&sk);
    let pk_bytes = original_pk.to_bytes();
    assert_eq!(
        pk_bytes.len(),
        PUBLIC_KEY_LENGTH,
        "Serialized public key should be exactly PUBLIC_KEY_LENGTH bytes"
    );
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
