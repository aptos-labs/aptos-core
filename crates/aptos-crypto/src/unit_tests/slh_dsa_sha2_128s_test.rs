// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    slh_dsa_sha2_128s::{PrivateKey, PublicKey, Signature, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH},
    traits::{Signature as SignatureTrait, SigningKey, Uniform},
};
use rand::{rngs::StdRng, SeedableRng};

// Deterministically derive a keypair from a fixed seed so the tests are reproducible.
fn keypair(seed: u64) -> (PrivateKey, PublicKey) {
    let mut rng = StdRng::seed_from_u64(seed);
    let private_key = PrivateKey::generate(&mut rng);
    let public_key: PublicKey = (&private_key).into();
    (private_key, public_key)
}

#[test]
fn verifies_a_valid_signature() {
    let (sk, pk) = keypair(1);
    let message: &[u8] = b"aptos slh-dsa sha2-128s test message";
    let sig = sk.sign_arbitrary_message(message);
    assert!(
        sig.verify_arbitrary_msg(message, &pk).is_ok(),
        "a signature over the message must verify under the matching public key"
    );
}

#[test]
fn rejects_a_tampered_signature() {
    let (sk, pk) = keypair(2);
    let message: &[u8] = b"aptos slh-dsa sha2-128s test message";
    let sig = sk.sign_arbitrary_message(message);

    // A single flipped byte keeps the length valid, so it still deserializes, but
    // it must no longer verify against the original message.
    let mut bytes = sig.to_bytes();
    bytes[0] ^= 0x01;
    let tampered = Signature::try_from(&bytes[..])
        .expect("an SLH-DSA signature is only length checked on deserialization");
    assert!(
        tampered.verify_arbitrary_msg(message, &pk).is_err(),
        "a tampered signature must not verify"
    );
}

#[test]
fn rejects_signature_under_the_wrong_key() {
    let (sk1, _pk1) = keypair(3);
    let (_sk2, pk2) = keypair(4);
    let message: &[u8] = b"aptos slh-dsa sha2-128s test message";
    let sig = sk1.sign_arbitrary_message(message);
    assert!(
        sig.verify_arbitrary_msg(message, &pk2).is_err(),
        "a signature made by one key must not verify under an unrelated key"
    );
}

#[test]
fn rejects_signature_over_a_different_message() {
    let (sk, pk) = keypair(5);
    let signed: &[u8] = b"the message that was signed";
    let other: &[u8] = b"a different message";
    let sig = sk.sign_arbitrary_message(signed);
    assert!(
        sig.verify_arbitrary_msg(other, &pk).is_err(),
        "a signature must not verify against a different message"
    );
}

#[test]
fn rejects_malformed_signature_lengths() {
    let too_short = [0u8; SIGNATURE_LENGTH - 1];
    assert!(
        Signature::try_from(&too_short[..]).is_err(),
        "a signature shorter than SIGNATURE_LENGTH must be rejected"
    );
    let too_long = [0u8; SIGNATURE_LENGTH + 1];
    assert!(
        Signature::try_from(&too_long[..]).is_err(),
        "a signature longer than SIGNATURE_LENGTH must be rejected"
    );
}

#[test]
fn rejects_malformed_public_key_lengths() {
    let too_short = [0u8; PUBLIC_KEY_LENGTH - 1];
    assert!(
        PublicKey::try_from(&too_short[..]).is_err(),
        "a public key shorter than PUBLIC_KEY_LENGTH must be rejected"
    );
    let too_long = [0u8; PUBLIC_KEY_LENGTH + 1];
    assert!(
        PublicKey::try_from(&too_long[..]).is_err(),
        "a public key longer than PUBLIC_KEY_LENGTH must be rejected"
    );
}

#[test]
fn signing_is_deterministic() {
    let (sk, pk) = keypair(6);
    let message: &[u8] = b"aptos slh-dsa sha2-128s test message";
    // This module signs with the pure, non randomized SLH-DSA signer, so the same
    // key and message always produce the same signature.
    let first = sk.sign_arbitrary_message(message);
    let second = sk.sign_arbitrary_message(message);
    assert_eq!(
        first.to_bytes(),
        second.to_bytes(),
        "non randomized SLH-DSA signing must be deterministic"
    );
    assert!(first.verify_arbitrary_msg(message, &pk).is_ok());
}

// Known answer key generation vectors for SLH-DSA-SHA2-128s taken from the NIST
// ACVP SLH-DSA-keyGen-FIPS205 test suite
// (https://github.com/usnistgov/ACVP-Server, gen-val/json-files). Each row is the
// private seed triple (SK.seed, SK.prf, PK.seed) and the expected encoded public
// key (PK.seed || PK.root). Aptos stores the three 16 byte seeds as the private
// key and recomputes PK.root on deserialization, so this pins key generation to
// FIPS 205.
const ACVP_KEYGEN_KAT: &[(&str, &str, &str, &str)] = &[
    (
        "1010A04FBDBBE331EF54E52B4E58BCB0",
        "0A7334AC5998AF386CD155D989D6246C",
        "50DB57E8F03F02B7C670E4611F07C8CF",
        "50DB57E8F03F02B7C670E4611F07C8CF3C91E93CD3E8586312337465D64B2056",
    ),
    (
        "B7B737F12B3126A62C1AB73D2CA01ADE",
        "C2167A2459932E6FF8F10367F8467F46",
        "9F564C6AB55A5F663F8BC049666EFC89",
        "9F564C6AB55A5F663F8BC049666EFC896B21ACB2ABF1D74E993FC76E06DB1962",
    ),
    (
        "B5115CE989668E700771AB7FE5B8F3E1",
        "AC448A60890EBB7A2335FB38DB696E17",
        "8096548A91C3A0F686BA9ACFBC0D06A8",
        "8096548A91C3A0F686BA9ACFBC0D06A81F878F269B0687BE4FA53264A8556C85",
    ),
    (
        "6B2D67CDB05FA1A24FF5DD4881509C48",
        "D1D9D7721D5C9FD194AA18FF1F1C6572",
        "95D6A52C52D83790DF43608E80F6D4F7",
        "95D6A52C52D83790DF43608E80F6D4F7DAC02EA78453B5F6247F9157A32C941A",
    ),
];

#[test]
fn matches_nist_acvp_keygen_vectors() {
    for (i, (sk_seed, sk_prf, pk_seed, expected_pk)) in ACVP_KEYGEN_KAT.iter().enumerate() {
        let mut sk_bytes = hex::decode(sk_seed).unwrap();
        sk_bytes.extend(hex::decode(sk_prf).unwrap());
        sk_bytes.extend(hex::decode(pk_seed).unwrap());

        let private_key = PrivateKey::try_from(&sk_bytes[..])
            .expect("the 48 byte seed triple is a valid SLH-DSA private key");
        let public_key: PublicKey = (&private_key).into();

        assert_eq!(
            public_key.to_bytes(),
            hex::decode(expected_pk).unwrap(),
            "derived public key must match NIST ACVP vector {}",
            i + 1
        );
    }
}
