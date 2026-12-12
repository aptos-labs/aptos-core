// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The shared Aptos vector `test_vectors/ml_dsa_44_vectors.json` (which the SDKs check too).
//!
//! `crate::ml_dsa_44` is backed by mldsa-native (portable C), through the `aptos-mldsa-native`
//! wrapper crate. These tests pin what aptos-crypto builds on top of it: deriving the key pair
//! from the 32-byte seed, the AIP-80 and BCS encodings, and the FIPS 204 deterministic
//! signature, which the crate's signing path reproduces byte-for-byte.
//!
//! The tests of the implementation itself (NIST ACVP and Wycheproof vectors, and malicious
//! inputs such as forged hint encodings) live with it, in
//! <https://github.com/aptos-labs/aptos-mldsa-native>, and are run by that repository's CI.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey, Signature, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH},
    traits::{Signature as SignatureTrait, SigningKey, ValidCryptoMaterialStringExt},
};
use aptos_mldsa_native as mldsa;
use serde_json::Value;
use sha2::{Digest, Sha256};

/// ML-DSA-44 parameters used to locate fields inside `sigEncode(c̃, z, h)`.
const C_TILDE_LENGTH: usize = 32; // λ/4
const Z_LENGTH: usize = 4 * 576; // ℓ * 32 * (1 + bitlen(γ1 - 1))

const APTOS_VECTORS: &str = include_str!("../../../test_vectors/ml_dsa_44_vectors.json");

fn parse(json: &str) -> Value {
    serde_json::from_str(json).expect("vector file must be valid JSON")
}

fn hex_field(v: &Value, key: &str) -> Vec<u8> {
    hex::decode(
        v[key]
            .as_str()
            .unwrap_or_else(|| panic!("missing field {}", key)),
    )
    .unwrap_or_else(|_| panic!("field {} must be hex", key))
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing field {}", key))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[test]
fn test_aptos_vector_metadata() {
    let v = parse(APTOS_VECTORS);
    assert_eq!(v["scheme"], "ml-dsa-44");
}

#[test]
fn test_aptos_vector_seed_to_public_key() {
    let sv = &parse(APTOS_VECTORS)["seed_vector"];
    let seed = hex_field(sv, "seed_hex");
    let sk = PrivateKey::try_from(seed.as_slice()).unwrap();
    let pk = PublicKey::from(&sk);

    assert_eq!(pk.to_bytes(), hex_field(sv, "public_key_hex"));
    assert_eq!(pk.to_bytes().len(), PUBLIC_KEY_LENGTH);
    // The 32-byte private key round-trips (the expanded key is recomputed, never stored).
    assert_eq!(sk.to_bytes(), seed);

    // AIP-80 private key encoding.
    let aip80 = str_field(sv, "aip80_private_key");
    assert_eq!(sk.to_aip_80_string().unwrap(), aip80);
    let parsed = PrivateKey::from_encoded_string(aip80).unwrap();
    assert_eq!(PublicKey::from(&parsed), pk);

    // BCS of the bare public key is a uleb128 length prefix (1312 = 0xa0 0x0a) followed by
    // the raw key bytes.
    let bcs_pk = bcs::to_bytes(&pk).unwrap();
    assert_eq!(bcs_pk[..2], [0xA0, 0x0A]);
    assert_eq!(bcs_pk[2..], pk.to_bytes()[..]);
}

#[test]
fn test_aptos_vector_deterministic_signature() {
    let sv = &parse(APTOS_VECTORS)["signature_vector"];
    let seed = hex_field(sv, "seed_hex");
    let sk = PrivateKey::try_from(seed.as_slice()).unwrap();
    let pk = PublicKey::from(&sk);
    assert_eq!(pk.to_bytes(), hex_field(sv, "public_key_hex"));

    let msg = hex_field(sv, "message_hex");
    assert_eq!(msg, str_field(sv, "message_utf8").as_bytes());

    // FIPS 204 pure ML-DSA-44, empty context, deterministic (rnd = 0^32).
    let expected = hex_field(sv, "deterministic_signature_hex");
    assert_eq!(expected.len(), SIGNATURE_LENGTH);
    assert_eq!(
        sha256_hex(&expected),
        str_field(sv, "deterministic_signature_sha256_hex")
    );

    // mldsa-native reproduces it from the seed alone, through `aptos-mldsa-native` directly...
    assert_native_signature_matches(&seed, &pk, &msg, &expected);
    // ...and `crate::ml_dsa_44`'s own signing path does with rnd = 0^32.
    let ours = sk.sign_arbitrary_message_with_rnd(&msg, &[0u8; 32]);
    assert_eq!(ours.to_bytes(), expected);

    // The vector signature verifies under `crate::ml_dsa_44`; tampered ones do not.
    assert_only_it_verifies(&expected, &msg, &pk);

    // Our (hedged) signatures differ from the deterministic one, and verify under the same key.
    let sig = <PrivateKey as SigningKey>::sign_arbitrary_message(&sk, &msg);
    assert_ne!(sig.to_bytes(), expected);
    sig.verify_arbitrary_msg(&msg, &pk).unwrap();
}

/// Checks that `aptos-mldsa-native`, from `seed` alone, derives `pk` and signs `msg` as
/// `expected` (pure ML-DSA-44, empty context, rnd = 0^32).
fn assert_native_signature_matches(seed: &[u8], pk: &PublicKey, msg: &[u8], expected: &[u8]) {
    let seed_bytes = <[u8; mldsa::SEED_BYTES]>::try_from(seed).unwrap();
    let mut native_pk = [0u8; mldsa::PUBLIC_KEY_BYTES];
    let mut native_sk = [0u8; mldsa::SECRET_KEY_BYTES];
    mldsa::keypair_from_seed(&seed_bytes, &mut native_pk, &mut native_sk).unwrap();
    assert_eq!(native_pk[..], pk.to_bytes()[..]);
    let mut native_sig = [0u8; mldsa::SIGNATURE_BYTES];
    mldsa::sign(
        &mut native_sig,
        msg,
        b"",
        &[0u8; mldsa::RND_BYTES],
        &native_sk,
    )
    .unwrap();
    assert_eq!(native_sig[..], expected[..]);
}

/// Checks that the signature `expected` verifies on `msg` under `pk`, but not on another message
/// nor with one bit flipped in c̃, z or the hints.
fn assert_only_it_verifies(expected: &[u8], msg: &[u8], pk: &PublicKey) {
    let vsig = Signature::try_from(expected).unwrap();
    vsig.verify_arbitrary_msg(msg, pk).unwrap();
    assert!(vsig.verify_arbitrary_msg(b"hello aptos!", pk).is_err());
    for i in [
        0,
        C_TILDE_LENGTH,
        C_TILDE_LENGTH + Z_LENGTH,
        SIGNATURE_LENGTH - 1,
    ] {
        let mut tampered = expected.to_vec();
        tampered[i] ^= 1;
        let tsig = Signature::try_from(tampered.as_slice()).unwrap();
        assert!(tsig.verify_arbitrary_msg(msg, pk).is_err());
    }
}
