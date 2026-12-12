// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Mutated ML-DSA-44 signatures, and honest ones under another message or public key, are
//! rejected, without panicking, through the API a transaction authenticator uses
//! (`PublicKey`/`Signature::try_from`, then `Signature::verify`). This is strong unforgeability:
//! no other encoding of a valid signature is accepted, as a second encoding would give a second
//! transaction hash. The mutations are driven by a seeded RNG, so that failures reproduce.

use crate::{
    ml_dsa_44::{PrivateKey, PublicKey, Signature, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH},
    test_utils::TestAptosCrypto,
    traits::{signing_message, Signature as SignatureTrait, Uniform},
};
use rand::{rngs::StdRng, Rng, RngCore, SeedableRng};

/// ML-DSA-44 parameters used to locate fields inside `sigEncode(c̃, z, h)`.
const C_TILDE_LENGTH: usize = 32; // λ/4
const Z_LENGTH: usize = 4 * 576; // ℓ * 32 * (1 + bitlen(γ1 - 1))
const OMEGA: usize = 80;
const K: usize = 4;
/// Offset of the hint section (ω + k bytes).
const HINTS: usize = C_TILDE_LENGTH + Z_LENGTH;
/// Offset of the k cumulative hint counts.
const COUNTS: usize = HINTS + OMEGA;

/// Deserializes `pk` and `sig` with the crate's length-checked `try_from` (as a transaction
/// authenticator would) and verifies `sig` on `message` with `Signature::verify`. All inputs
/// here have the right lengths, so any rejection comes from verification itself.
fn crate_verify(pk: &[u8], message: &TestAptosCrypto, sig: &[u8]) -> bool {
    let pk = PublicKey::try_from(pk).expect("public key of the right length");
    let sig = Signature::try_from(sig).expect("signature of the right length");
    sig.verify(message, &pk).is_ok()
}

#[test]
fn test_mutated_signatures_are_rejected() {
    // Fixed RNG seed, and signing randomness drawn from it, so that any failure is reproducible.
    let mut rng = StdRng::seed_from_u64(0x4D4C_2D44_5341_3434);
    let (mut sigs, mut mutants) = (0, 0);

    for i in 0..24 {
        let sk = PrivateKey::generate(&mut rng);
        let pk = PublicKey::from(&sk);

        let mut payload = vec![0u8; [0, 1, 32, 100, 1000][i % 5]];
        rng.fill_bytes(&mut payload);
        let message = TestAptosCrypto(hex::encode(&payload));
        let signing_msg = signing_message(&message).unwrap();

        // Deterministic (rnd = 0^32) and hedged signatures, over the same signing message
        // `PrivateKey::sign` uses.
        let mut rnd = [0u8; 32];
        rng.fill_bytes(&mut rnd);
        for r in [[0u8; 32], rnd] {
            let sig = sk.sign_arbitrary_message_with_rnd(&signing_msg, &r);
            sig.verify(&message, &pk).unwrap();
            sigs += 1;
            mutants += assert_mutants_and_other_inputs_rejected(&sig, &message, &pk, &mut rng);
        }
    }
    assert_eq!(sigs, 24 * 2);
    assert!(mutants > sigs * 10, "only {} mutants", mutants);
}

/// Checks that mutated copies of `sig` are rejected, and so is `sig` under a different message
/// or public key. Returns the number of mutants.
fn assert_mutants_and_other_inputs_rejected(
    sig: &Signature,
    message: &TestAptosCrypto,
    pk: &PublicKey,
    rng: &mut StdRng,
) -> usize {
    let pk_bytes = pk.to_bytes();
    let mutants = mutate_signature(&sig.0, rng);
    for m in &mutants {
        assert!(
            !crate_verify(&pk_bytes, message, m),
            "mutated signature accepted"
        );
    }

    let other_message = TestAptosCrypto(format!("{}00", message.0));
    assert!(sig.verify(&other_message, pk).is_err());
    let mut other_pk = pk_bytes.clone();
    other_pk[rng.gen_range(0, PUBLIC_KEY_LENGTH)] ^= 1 << rng.gen_range(0, 8);
    assert!(!crate_verify(&other_pk, message, &sig.to_bytes()));
    mutants.len()
}

/// Returns mutated copies of `sig` that differ from it in at least one byte: random bit flips
/// in each region, targeted out-of-range `z` coefficients, and hint-section tweaks (counts,
/// order, padding).
fn mutate_signature(sig: &[u8; SIGNATURE_LENGTH], rng: &mut StdRng) -> Vec<Vec<u8>> {
    let mut out = bit_flips(sig, rng);
    out.extend(out_of_range_z(sig));
    out.extend(hint_count_mutations(sig, rng));
    out.extend(hint_index_mutations(sig));
    out.retain(|m| m[..] != sig[..]);
    out
}

/// Random single-bit flips in c̃, z, the hint indices and the hint counts.
fn bit_flips(sig: &[u8; SIGNATURE_LENGTH], rng: &mut StdRng) -> Vec<Vec<u8>> {
    let mut out = vec![];
    for (start, end) in [
        (0, C_TILDE_LENGTH),
        (C_TILDE_LENGTH, HINTS),
        (HINTS, COUNTS),
        (COUNTS, SIGNATURE_LENGTH),
    ] {
        for _ in 0..2 {
            let mut m = sig.to_vec();
            m[rng.gen_range(start, end)] ^= 1 << rng.gen_range(0, 8);
            out.push(m);
        }
    }
    out
}

/// z[0][0] encoded as 0 (i.e., z = γ1) and as 2^18 - 1 (i.e., z = -γ1 + 1): both violate
/// ‖z‖∞ < γ1 - β. Coefficients are 18-bit little-endian packed.
fn out_of_range_z(sig: &[u8; SIGNATURE_LENGTH]) -> Vec<Vec<u8>> {
    let mut out = vec![];
    for all_ones in [false, true] {
        let mut m = sig.to_vec();
        let i = C_TILDE_LENGTH;
        if all_ones {
            m[i] = 0xFF;
            m[i + 1] = 0xFF;
            m[i + 2] |= 0x03;
        } else {
            m[i] = 0;
            m[i + 1] = 0;
            m[i + 2] &= !0x03;
        }
        out.push(m);
    }
    out
}

/// Hint counts: bump one, exceed ω, make them decrease.
fn hint_count_mutations(sig: &[u8; SIGNATURE_LENGTH], rng: &mut StdRng) -> Vec<Vec<u8>> {
    let mut bumped = sig.to_vec();
    let j = COUNTS + rng.gen_range(0, K);
    bumped[j] = bumped[j].wrapping_add(1);
    let mut above_omega = sig.to_vec();
    above_omega[SIGNATURE_LENGTH - 1] = (OMEGA + 1) as u8;
    let mut decreasing = sig.to_vec();
    decreasing[COUNTS] = decreasing[SIGNATURE_LENGTH - 1].wrapping_add(1);
    vec![bumped, above_omega, decreasing]
}

/// Hint indices: swap the first two (breaks the strictly-increasing order), duplicate the
/// first one, and set a padding slot (after the last used index) to a non-zero value.
fn hint_index_mutations(sig: &[u8; SIGNATURE_LENGTH]) -> Vec<Vec<u8>> {
    let mut out = vec![];
    let used = sig[SIGNATURE_LENGTH - 1] as usize;
    if used >= 2 {
        let mut m = sig.to_vec();
        m.swap(HINTS, HINTS + 1);
        out.push(m);
        let mut m = sig.to_vec();
        m[HINTS + 1] = m[HINTS];
        out.push(m);
    }
    if used < OMEGA {
        let mut m = sig.to_vec();
        m[HINTS + OMEGA - 1] = 0xFF;
        out.push(m);
    }
    out
}
