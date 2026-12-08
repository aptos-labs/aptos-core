// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Cross-SDK known-answer tests for SLH-DSA-SHA2-128s.
//!
//! `test_vectors/slh_dsa_sha2_128s_vectors.json` is byte-identical to the fixture shipped in the
//! TypeScript, Go, Python, Rust and Java SDKs. Pinning it here makes any change in the
//! underlying `slh-dsa` crate that would alter key derivation, encoding or (deterministic)
//! signing output fail in aptos-core, not only in the SDKs.

use crate::{
    slh_dsa_sha2_128s::{PrivateKey, PublicKey, Signature, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH},
    traits::{Signature as SignatureTrait, SigningKey, ValidCryptoMaterialStringExt},
};
use serde_json::Value;
use sha2::{Digest, Sha256};

const VECTORS: &str = include_str!("../../test_vectors/slh_dsa_sha2_128s_vectors.json");

fn vectors() -> Value {
    serde_json::from_str(VECTORS).expect("vector file must be valid JSON")
}

fn hex_field(v: &Value, key: &str) -> Vec<u8> {
    hex::decode(v[key].as_str().expect("field must be a string")).expect("field must be hex")
}

#[test]
fn test_vector_metadata() {
    let v = vectors();
    assert_eq!(v["scheme"], "slh-dsa-sha2-128s");
}

#[test]
fn test_vector_seed_to_public_key() {
    let sv = &vectors()["seed_vector"];
    let sk = PrivateKey::try_from(hex_field(sv, "seed_hex").as_slice()).unwrap();
    let pk = PublicKey::from(&sk);

    assert_eq!(pk.to_bytes(), hex_field(sv, "public_key_hex"));
    assert_eq!(pk.to_bytes().len(), PUBLIC_KEY_LENGTH);
    // The 48-byte private key round-trips (PK.root is recomputed, never stored).
    assert_eq!(sk.to_bytes(), hex_field(sv, "seed_hex"));

    // AIP-80 private key encoding.
    let aip80 = sv["aip80_private_key"].as_str().unwrap();
    assert_eq!(sk.to_aip_80_string().unwrap(), aip80);
    let parsed = PrivateKey::from_encoded_string(aip80).unwrap();
    assert_eq!(PublicKey::from(&parsed), pk);

    // BCS of the bare public key is a uleb128 length prefix followed by the 32 bytes. The SDKs'
    // `bcs_any_public_key_hex` is the same bytes behind the AnyPublicKey variant tag (5).
    let bcs_pk = bcs::to_bytes(&pk).unwrap();
    let mut expected_any = vec![5u8];
    expected_any.extend_from_slice(&bcs_pk);
    assert_eq!(expected_any, hex_field(sv, "bcs_any_public_key_hex"));
}

#[test]
fn test_vector_deterministic_signature() {
    let sv = &vectors()["signature_vector"];
    let sk = PrivateKey::try_from(hex_field(sv, "seed_hex").as_slice()).unwrap();
    let pk = PublicKey::from(&sk);
    assert_eq!(pk.to_bytes(), hex_field(sv, "public_key_hex"));

    let msg = hex_field(sv, "message_hex");
    assert_eq!(msg, sv["message_utf8"].as_str().unwrap().as_bytes());

    // FIPS 205 pure SLH-DSA, empty context, deterministic (opt_rand = PK.seed).
    let sig = <PrivateKey as SigningKey>::sign_arbitrary_message(&sk, &msg);
    let expected = hex_field(sv, "deterministic_signature_hex");
    assert_eq!(expected.len(), SIGNATURE_LENGTH);
    assert_eq!(sig.to_bytes(), expected);
    assert_eq!(
        hex::encode(Sha256::digest(&expected)),
        sv["deterministic_signature_sha256_hex"].as_str().unwrap()
    );

    // The vector signature verifies; a tampered one does not.
    let vsig = Signature::try_from(expected.as_slice()).unwrap();
    vsig.verify_arbitrary_msg(&msg, &pk).unwrap();
    let mut tampered = expected.clone();
    tampered[100] ^= 1;
    let tsig = Signature::try_from(tampered.as_slice()).unwrap();
    assert!(tsig.verify_arbitrary_msg(&msg, &pk).is_err());
    assert!(vsig.verify_arbitrary_msg(b"hello aptos!", &pk).is_err());
}
