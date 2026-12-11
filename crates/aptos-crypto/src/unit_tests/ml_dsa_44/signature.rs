// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! ML-DSA-44 signatures: deserialization, serialization round trips and the dummy signature.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey, Signature, SIGNATURE_LENGTH},
    traits::{CryptoMaterialError, Signature as SignatureTrait, SigningKey, Uniform},
};

#[test]
fn test_signature_serialization_wrong_length() {
    for len in [0, 64, SIGNATURE_LENGTH - 1, SIGNATURE_LENGTH + 1, 3309] {
        let bytes = vec![0u8; len];
        assert_eq!(
            Signature::try_from(&bytes[..]),
            Err(CryptoMaterialError::WrongLengthError),
            "Should reject signatures of length {}",
            len
        );
    }
}

#[test]
fn test_signature_serialization_round_trip() {
    let sk = PrivateKey::generate(&mut rand::thread_rng());
    let pk = PublicKey::from(&sk);
    let message = [0x42u8; 32];
    let original_sig = sk.sign_arbitrary_message(&message);
    assert!(
        original_sig.verify_arbitrary_msg(&message, &pk).is_ok(),
        "Original signature should verify correctly"
    );
    let sig_bytes = original_sig.to_bytes();
    assert_eq!(
        sig_bytes.len(),
        Signature::LENGTH,
        "Serialized signature should be exactly SIGNATURE_LENGTH bytes"
    );
    let deserialized_sig = Signature::try_from(&sig_bytes[..])
        .expect("Should be able to deserialize signature from bytes");
    assert_eq!(
        original_sig, deserialized_sig,
        "Deserialized signature should be equal to the original"
    );
    assert!(
        deserialized_sig.verify_arbitrary_msg(&message, &pk).is_ok(),
        "Deserialized signature should still verify correctly"
    );

    // BCS and JSON round-trips.
    let bcs_bytes = bcs::to_bytes(&original_sig).unwrap();
    assert_eq!(
        bcs::from_bytes::<Signature>(&bcs_bytes).unwrap(),
        original_sig
    );
    let json = serde_json::to_string(&original_sig).unwrap();
    assert_eq!(
        serde_json::from_str::<Signature>(&json).unwrap(),
        original_sig
    );
}

#[test]
fn test_dummy_signature_deserializes() {
    // Create a dummy signature by deserializing some dummy bytes.
    // This test simply ensures this doesn't panic.
    let _ = Signature::dummy_signature();
}

#[test]
fn test_dummy_signature_does_not_verify() {
    let sk = PrivateKey::generate(&mut rand::thread_rng());
    let pk = PublicKey::from(&sk);
    assert!(Signature::dummy_signature()
        .verify_arbitrary_msg(b"message", &pk)
        .is_err());
}
