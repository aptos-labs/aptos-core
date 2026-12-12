// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Golden tests for `crate::ml_dsa_44`, against `test_vectors/ml_dsa_44_vectors.json` (which the
//! SDKs check too): fixed inputs give exactly the expected keys, encodings and signature.
//!
//! The tests of the implementation itself (NIST ACVP and Wycheproof vectors, malicious inputs)
//! live with it, in <https://github.com/aptos-labs/aptos-mldsa-native>.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey, Signature},
    traits::{Signature as SignatureTrait, SigningKey, ValidCryptoMaterialStringExt},
};
use serde_json::Value;

const VECTORS: &str = include_str!("../../test_vectors/ml_dsa_44_vectors.json");

fn vectors() -> Value {
    serde_json::from_str(VECTORS).expect("vector file must be valid JSON")
}

fn hex_field(v: &Value, key: &str) -> Vec<u8> {
    hex::decode(v[key].as_str().expect("field must be a string")).expect("field must be hex")
}

fn private_key(v: &Value) -> PrivateKey {
    PrivateKey::try_from(hex_field(v, "seed_hex").as_slice()).unwrap()
}

#[test]
fn test_seed_to_keys() {
    let sv = &vectors()["seed_vector"];
    let (sk, seed) = (private_key(sv), hex_field(sv, "seed_hex"));
    let pk_bytes = hex_field(sv, "public_key_hex");
    assert_eq!(PublicKey::from(&sk).to_bytes(), pk_bytes);
    assert_eq!(sk.to_bytes(), seed);

    let aip80 = sv["aip80_private_key"].as_str().unwrap();
    assert_eq!(sk.to_aip_80_string().unwrap(), aip80);
    let parsed = PrivateKey::from_encoded_string(aip80).unwrap();
    assert_eq!(parsed.to_bytes(), seed);

    // BCS: the uleb128 length (1,312 = A0 0A), then the raw public key.
    let bcs_pk = bcs::to_bytes(&PublicKey::from(&sk)).unwrap();
    assert_eq!(bcs_pk, [&[0xA0, 0x0A][..], &pk_bytes].concat());
}

#[test]
fn test_deterministic_signature() {
    let sv = &vectors()["signature_vector"];
    let msg = hex_field(sv, "message_hex");
    let expected = hex_field(sv, "deterministic_signature_hex");
    let sig = private_key(sv).sign_arbitrary_message_with_rnd(&msg, &[0u8; 32]);
    assert_eq!(sig.to_bytes(), expected);

    // BCS: the uleb128 length (2,420 = F4 12), then the raw signature.
    let bcs_sig = bcs::to_bytes(&sig).unwrap();
    assert_eq!(bcs_sig, [&[0xF4, 0x12][..], &expected].concat());

    let pk = PublicKey::try_from(hex_field(sv, "public_key_hex").as_slice()).unwrap();
    let golden = Signature::try_from(expected.as_slice()).unwrap();
    golden.verify_arbitrary_msg(&msg, &pk).unwrap();
    assert!(golden.verify_arbitrary_msg(b"hello aptos!", &pk).is_err());

    // Regular signing draws a fresh `rnd`, so it does not reproduce the rnd = 0^32 signature.
    let randomized = private_key(sv).sign_arbitrary_message(&msg);
    assert_ne!(randomized.to_bytes(), expected);
}

#[test]
fn test_private_key_debug_and_display_are_elided() {
    let sk = private_key(&vectors()["seed_vector"]);
    assert_eq!(format!("{:?}", sk), "<elided secret for PrivateKey>");
    assert_eq!(format!("{}", sk), "<elided secret for PrivateKey>");
}
