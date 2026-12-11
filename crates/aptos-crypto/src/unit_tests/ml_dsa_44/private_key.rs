// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! ML-DSA-44 private keys: deserialization, generation, serialization round trips, silent
//! printing and cloning.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey, PRIVATE_KEY_LENGTH},
    traits::{CryptoMaterialError, Signature as SignatureTrait, SigningKey, Uniform},
};
use rand::{rngs::StdRng, SeedableRng};

#[test]
fn test_private_key_serialization_wrong_length() {
    // Test that deserializing with wrong length fails
    for len in [0, 1, PRIVATE_KEY_LENGTH - 1, PRIVATE_KEY_LENGTH + 1, 2560] {
        let bytes = vec![0u8; len];
        assert_eq!(
            PrivateKey::try_from(&bytes[..]),
            Err(CryptoMaterialError::WrongLengthError),
            "Should reject private keys of length {}",
            len
        );
    }
}

#[test]
fn test_private_key_serialization_different_keys() {
    // Test that different bytes produce different keys
    let sk_bytes_1 = [0x01u8; PRIVATE_KEY_LENGTH];
    let sk_bytes_2 = [0x02u8; PRIVATE_KEY_LENGTH];
    let key1 = PrivateKey::try_from(&sk_bytes_1[..]).expect("Should create key from sk_bytes_1");
    let key2 = PrivateKey::try_from(&sk_bytes_2[..]).expect("Should create key from sk_bytes_2");
    assert_ne!(
        PublicKey::from(&key1).to_bytes(),
        PublicKey::from(&key2).to_bytes(),
        "Different seed bytes should produce different public keys"
    );
}

#[test]
fn test_private_key_uniform_generation_different() {
    // Test that two randomly generated private keys via Uniform trait are different
    let mut rng = rand::thread_rng();
    let key1 = PrivateKey::generate(&mut rng);
    let key2 = PrivateKey::generate(&mut rng);
    assert_ne!(
        key1, key2,
        "Two randomly generated private keys should be different"
    );
    assert_ne!(
        key1.to_bytes(),
        key2.to_bytes(),
        "Serialized bytes of two randomly generated keys should be different"
    );
    assert_ne!(
        PublicKey::from(&key1),
        PublicKey::from(&key2),
        "Public keys derived from two different private keys should be different"
    );
}

#[test]
fn test_private_key_generation_is_deterministic_given_rng() {
    // Key generation only consumes the 32-byte seed from the RNG.
    let key1 = PrivateKey::generate(&mut StdRng::from_seed([7u8; 32]));
    let key2 = PrivateKey::generate(&mut StdRng::from_seed([7u8; 32]));
    assert_eq!(key1, key2);
    assert_eq!(PublicKey::from(&key1), PublicKey::from(&key2));

    let mut seed = [0u8; PRIVATE_KEY_LENGTH];
    ::rand::RngCore::fill_bytes(&mut StdRng::from_seed([7u8; 32]), &mut seed);
    assert_eq!(key1.to_bytes(), seed.to_vec());
}

#[test]
fn test_private_key_serialization_round_trip() {
    let original_sk = PrivateKey::generate(&mut rand::thread_rng());
    let sk_bytes = original_sk.to_bytes();
    assert_eq!(
        sk_bytes.len(),
        PRIVATE_KEY_LENGTH,
        "Serialized key should be exactly PRIVATE_KEY_LENGTH bytes"
    );
    let deserialized_sk = PrivateKey::try_from(&sk_bytes[..])
        .expect("Should be able to deserialize key from sk_bytes bytes");
    assert_eq!(original_sk, deserialized_sk, "Keys should be the same");
    assert_eq!(
        PublicKey::from(&original_sk).to_bytes(),
        PublicKey::from(&deserialized_sk).to_bytes(),
        "Deserialized key should produce the same public key"
    );

    // BCS (non-human-readable) and JSON (human-readable, AIP-80 style hex) round-trips.
    let bcs_bytes = bcs::to_bytes(&original_sk).unwrap();
    assert_eq!(bcs_bytes.len(), 1 + PRIVATE_KEY_LENGTH);
    assert_eq!(
        bcs::from_bytes::<PrivateKey>(&bcs_bytes).unwrap(),
        original_sk
    );
    let json = serde_json::to_string(&original_sk).unwrap();
    assert_eq!(
        serde_json::from_str::<PrivateKey>(&json).unwrap(),
        original_sk
    );
}

#[test]
fn test_private_key_debug_and_display_are_silent() {
    let key = PrivateKey::try_from(&[0xABu8; PRIVATE_KEY_LENGTH][..]).unwrap();
    for s in [format!("{:?}", key), format!("{}", key)] {
        assert!(!s.to_lowercase().contains("abab"), "leaked secret: {}", s);
    }
}

#[test]
fn test_private_key_clone() {
    let original_key = PrivateKey::generate(&mut rand::thread_rng());
    let cloned_key = original_key.clone();
    assert_eq!(
        original_key, cloned_key,
        "Cloned private key should be equal to the original"
    );

    // The clone signs for the same public key.
    let pk = PublicKey::from(&original_key);
    assert_eq!(pk, PublicKey::from(&cloned_key));
    let sig = cloned_key.sign_arbitrary_message(b"clone");
    assert!(sig.verify_arbitrary_msg(b"clone", &pk).is_ok());
}
