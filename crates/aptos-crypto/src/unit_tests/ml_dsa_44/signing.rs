// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! ML-DSA-44 signing and verification with generated keys; signing is hedged.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey},
    traits::{Signature as SignatureTrait, SigningKey, Uniform},
};

#[test]
fn test_private_key_generate_and_use() {
    // Test that generated keys can be used for signing and verification
    let mut rng = rand::thread_rng();
    let key = PrivateKey::generate(&mut rng);
    let pubkey = PublicKey::from(&key);
    let test_message = b"test message";
    let signature = key.sign_arbitrary_message(test_message);
    assert!(
        signature
            .verify_arbitrary_msg(test_message, &pubkey)
            .is_ok(),
        "Generated key should produce valid signatures"
    );
    assert!(
        signature
            .verify_arbitrary_msg(b"wrong message", &pubkey)
            .is_err(),
        "Signature should not verify for wrong message"
    );
    let other_pubkey = PublicKey::from(&PrivateKey::generate(&mut rng));
    assert!(
        signature
            .verify_arbitrary_msg(test_message, &other_pubkey)
            .is_err(),
        "Signature should not verify under a different public key"
    );
}

#[test]
fn test_signing_is_hedged() {
    // Unlike SLH-DSA in this crate, ML-DSA signing is hedged (randomized): two signatures on
    // the same message differ, but both verify.
    let key = PrivateKey::generate(&mut rand::thread_rng());
    let pk = PublicKey::from(&key);
    let message = b"test message for hedged signing";
    let signature1 = key.sign_arbitrary_message(message);
    let signature2 = key.sign_arbitrary_message(message);
    assert_ne!(
        signature1, signature2,
        "Hedged signing should produce different signatures for the same message"
    );
    assert!(signature1.verify_arbitrary_msg(message, &pk).is_ok());
    assert!(signature2.verify_arbitrary_msg(message, &pk).is_ok());
}
