// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Degenerate ML-DSA-44 public keys and signatures are rejected, without panicking, through the
//! API a transaction authenticator uses (`PublicKey`/`Signature::try_from`, then
//! `Signature::verify`): z = 0, t1 = 0 or all-1023 keys, and constant keys and signatures.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey, Signature, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH},
    test_utils::TestAptosCrypto,
    traits::{Signature as SignatureTrait, SigningKey, Uniform},
};
use rand::{rngs::StdRng, SeedableRng};

/// ML-DSA-44 parameters used to locate fields inside `sigEncode(c̃, z, h)`.
const C_TILDE_LENGTH: usize = 32; // λ/4
const Z_LENGTH: usize = 4 * 576; // ℓ * 32 * (1 + bitlen(γ1 - 1))

/// Deserializes `pk` and `sig` with the crate's length-checked `try_from` (as a transaction
/// authenticator would) and verifies `sig` on `message` with `Signature::verify`. All inputs
/// here have the right lengths, so any rejection comes from verification itself.
fn crate_verify(pk: &[u8], message: &TestAptosCrypto, sig: &[u8]) -> bool {
    let pk = PublicKey::try_from(pk).expect("public key of the right length");
    let sig = Signature::try_from(sig).expect("signature of the right length");
    sig.verify(message, &pk).is_ok()
}

/// pkEncode(ρ, t1 = 0).
fn zero_t1_public_key(rho: &[u8; 32]) -> [u8; PUBLIC_KEY_LENGTH] {
    let mut pk = [0u8; PUBLIC_KEY_LENGTH];
    pk[..32].copy_from_slice(rho);
    pk
}

/// The z part of sigEncode for z = 0: BitPack(z, γ1 - 1, γ1) stores γ1 - z = 2^17 in 18 bits per
/// coefficient, least-significant bit first.
fn zero_z_encoding() -> [u8; Z_LENGTH] {
    let mut out = [0u8; Z_LENGTH];
    for coefficient in 0..(Z_LENGTH * 8 / 18) {
        let bit = coefficient * 18 + 17;
        out[bit / 8] |= 1 << (bit % 8);
    }
    out
}

#[test]
fn test_degenerate_public_keys_and_signatures() {
    let mut rng = StdRng::seed_from_u64(0x64_6567_656E);
    let sk = PrivateKey::generate(&mut rng);
    let pk = PublicKey::from(&sk).to_bytes();
    let message = TestAptosCrypto("degenerate".to_string());
    let sig = sk.sign(&message).unwrap().to_bytes();
    assert!(crate_verify(&pk, &message, &sig), "honest signature");

    // z = 0 under a real key.
    let mut zero_z = sig.clone();
    zero_z[C_TILDE_LENGTH..C_TILDE_LENGTH + Z_LENGTH].copy_from_slice(&zero_z_encoding());
    assert!(!crate_verify(&pk, &message, &zero_z), "real key, z = 0");

    // The honest signature and its z = 0 variant under ρ ‖ 0 (t1 = 0), under t1 with every
    // coefficient 2^10 - 1, and under all-ones / all-zero keys: rejected (and no panic). FIPS 204
    // does not validate public keys, so all of these deserialize.
    let rho = <[u8; 32]>::try_from(&pk[..32]).unwrap();
    let pk_t1_zero = zero_t1_public_key(&rho);
    let mut pk_t1_max = pk.clone();
    pk_t1_max[32..].fill(0xFF);
    for (what, key) in [
        ("t1 = 0", pk_t1_zero.to_vec()),
        ("t1 coefficients all 1023", pk_t1_max),
        ("all-ones key", vec![0xFF; PUBLIC_KEY_LENGTH]),
        ("all-zero key", vec![0; PUBLIC_KEY_LENGTH]),
    ] {
        assert!(!crate_verify(&key, &message, &sig), "{}", what);
        assert!(!crate_verify(&key, &message, &zero_z), "{}, z = 0", what);
    }

    // All-zero and all-ones signatures (z = -γ1 + 1 or γ1, out of range; malformed hints).
    for fill in [0x00, 0xFF] {
        let bogus = vec![fill; SIGNATURE_LENGTH];
        assert!(!crate_verify(&pk, &message, &bogus), "constant signature");
        assert!(
            !crate_verify(&pk_t1_zero, &message, &bogus),
            "constant signature, t1 = 0"
        );
    }
}
