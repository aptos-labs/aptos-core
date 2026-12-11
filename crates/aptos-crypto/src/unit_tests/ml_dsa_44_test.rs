// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Known-answer and differential tests for ML-DSA-44.
//!
//! `crate::ml_dsa_44` is backed by AWS-LC (`aws-lc-rs`). These tests check it against:
//!  - NIST ACVP vectors (`test_vectors/ml_dsa_44/acvp_*.json`),
//!  - Wycheproof vectors (`test_vectors/ml_dsa_44/wycheproof_*.json`), which cover malformed hint
//!    encodings, out-of-range `z`, wrong lengths, etc. (i.e., the strong-unforgeability edge
//!    cases that matter for transaction-hash malleability),
//!  - an independent implementation, libcrux's formally-verified portable ML-DSA (dev-dependency
//!    only), which also lets us reproduce deterministic signatures: AWS-LC only signs hedged.
//!
//! The vendored vector files are trimmed copies of the upstream files; see `source` in each file
//! and `test_vectors/ml_dsa_44/trim_vectors.py`. Outputs that are recomputed here are stored as
//! SHA-256 digests.
//!
//! aws-lc-rs exposes pure ML-DSA with an *empty* context string only (which is all Aptos uses),
//! so vectors with a non-empty context are checked with libcrux only.

use crate::{
    ml_dsa_44::{
        PrivateKey, PublicKey, Signature, PRIVATE_KEY_LENGTH, PUBLIC_KEY_LENGTH, SIGNATURE_LENGTH,
    },
    traits::{Signature as SignatureTrait, SigningKey, Uniform, ValidCryptoMaterialStringExt},
};
use aws_lc_rs::{
    encoding::AsRawBytes,
    signature::{PqdsaKeyPair, UnparsedPublicKey, ML_DSA_44, ML_DSA_44_SIGNING},
};
use libcrux_ml_dsa::ml_dsa_44::{
    portable as libcrux44, MLDSA44Signature, MLDSA44SigningKey, MLDSA44VerificationKey,
};
use rand::{rngs::StdRng, Rng, RngCore, SeedableRng};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Length of the expanded FIPS 204 ML-DSA-44 signing key (`skEncode`).
const EXPANDED_SK_LENGTH: usize = 2_560;
/// ML-DSA-44 parameters used to locate fields inside `sigEncode(c̃, z, h)`.
const C_TILDE_LENGTH: usize = 32; // λ/4
const Z_LENGTH: usize = 4 * 576; // ℓ * 32 * (1 + bitlen(γ1 - 1))
const OMEGA: usize = 80;
const K: usize = 4;

const APTOS_VECTORS: &str = include_str!("../../test_vectors/ml_dsa_44_vectors.json");
const ACVP_KEYGEN: &str = include_str!("../../test_vectors/ml_dsa_44/acvp_keygen.json");
const ACVP_SIGGEN: &str = include_str!("../../test_vectors/ml_dsa_44/acvp_siggen.json");
const ACVP_SIGVER: &str = include_str!("../../test_vectors/ml_dsa_44/acvp_sigver.json");
const WYCHEPROOF_VERIFY: &str = include_str!("../../test_vectors/ml_dsa_44/wycheproof_verify.json");
const WYCHEPROOF_SIGN_SEED: &str =
    include_str!("../../test_vectors/ml_dsa_44/wycheproof_sign_seed.json");

/////////////
// Helpers //
/////////////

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

fn opt_hex_field(v: &Value, key: &str) -> Vec<u8> {
    v.get(key).map(|_| hex_field(v, key)).unwrap_or_default()
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("missing field {}", key))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn tc_id(v: &Value) -> u64 {
    v["tcId"].as_u64().expect("tcId")
}

/// Verifies with `crate::ml_dsa_44` (i.e., AWS-LC), going through the same length-checked
/// deserialization a transaction authenticator would. Pure ML-DSA, empty context.
fn aptos_verify(pk: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let (Ok(pk), Ok(sig)) = (PublicKey::try_from(pk), Signature::try_from(sig)) else {
        return false;
    };
    sig.verify_arbitrary_msg(msg, &pk).is_ok()
}

/// Verifies with raw aws-lc-rs, bypassing our length checks. Pure ML-DSA, empty context.
fn aws_lc_verify(pk: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    UnparsedPublicKey::new(&ML_DSA_44, pk)
        .verify(msg, sig)
        .is_ok()
}

/// Verifies with libcrux portable ML-DSA-44 (pure, with the given context). Inputs of the wrong
/// length cannot even be represented, i.e., they are rejected.
fn libcrux_verify(pk: &[u8], msg: &[u8], ctx: &[u8], sig: &[u8]) -> bool {
    let (Ok(pk), Ok(sig)) = (
        <[u8; PUBLIC_KEY_LENGTH]>::try_from(pk),
        <[u8; SIGNATURE_LENGTH]>::try_from(sig),
    ) else {
        return false;
    };
    libcrux44::verify(
        &MLDSA44VerificationKey::new(pk),
        msg,
        ctx,
        &MLDSA44Signature::new(sig),
    )
    .is_ok()
}

/// Signs with libcrux portable ML-DSA-44 (pure, with the given context) using the given signing
/// randomness (`rnd = 0^32` is FIPS 204's deterministic variant).
fn libcrux_sign(
    sk: &MLDSA44SigningKey,
    msg: &[u8],
    ctx: &[u8],
    rnd: [u8; 32],
) -> Option<[u8; SIGNATURE_LENGTH]> {
    libcrux44::sign(sk, msg, ctx, rnd)
        .ok()
        .map(|sig| *sig.as_ref())
}

fn libcrux_signing_key(expanded_sk: &[u8]) -> MLDSA44SigningKey {
    MLDSA44SigningKey::new(
        <[u8; EXPANDED_SK_LENGTH]>::try_from(expanded_sk).expect("expanded sk length"),
    )
}

fn rnd_or_zero(v: &Value, key: &str) -> [u8; 32] {
    match v.get(key) {
        Some(_) => <[u8; 32]>::try_from(hex_field(v, key)).expect("rnd must be 32 bytes"),
        None => [0u8; 32],
    }
}

fn seed_array(seed: &[u8]) -> [u8; PRIVATE_KEY_LENGTH] {
    <[u8; PRIVATE_KEY_LENGTH]>::try_from(seed).expect("seed must be 32 bytes")
}

/////////////////////////////////////
// Aptos-level known-answer vector //
/////////////////////////////////////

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

    // libcrux derives the same public key from the same seed.
    let kp = libcrux44::generate_key_pair(seed_array(&seed));
    assert_eq!(kp.verification_key.as_slice(), pk.to_bytes().as_slice());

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

    // FIPS 204 pure ML-DSA-44, empty context, deterministic (rnd = 0^32), computed by libcrux.
    let expected = hex_field(sv, "deterministic_signature_hex");
    assert_eq!(expected.len(), SIGNATURE_LENGTH);
    assert_eq!(
        sha256_hex(&expected),
        str_field(sv, "deterministic_signature_sha256_hex")
    );
    let kp = libcrux44::generate_key_pair(seed_array(&seed));
    let libcrux_sig = libcrux_sign(&kp.signing_key, &msg, b"", [0u8; 32]).unwrap();
    assert_eq!(libcrux_sig.to_vec(), expected);

    // The vector signature verifies under `crate::ml_dsa_44`; tampered ones do not.
    let vsig = Signature::try_from(expected.as_slice()).unwrap();
    vsig.verify_arbitrary_msg(&msg, &pk).unwrap();
    assert!(vsig.verify_arbitrary_msg(b"hello aptos!", &pk).is_err());
    for i in [
        0,
        C_TILDE_LENGTH,
        C_TILDE_LENGTH + Z_LENGTH,
        SIGNATURE_LENGTH - 1,
    ] {
        let mut tampered = expected.clone();
        tampered[i] ^= 1;
        let tsig = Signature::try_from(tampered.as_slice()).unwrap();
        assert!(tsig.verify_arbitrary_msg(&msg, &pk).is_err());
    }

    // Our (hedged) signatures verify under libcrux.
    let sig = <PrivateKey as SigningKey>::sign_arbitrary_message(&sk, &msg);
    assert!(libcrux_verify(&pk.to_bytes(), &msg, b"", &sig.to_bytes()));
}

///////////////////////////
// NIST ACVP (FIPS 204) //
///////////////////////////

#[test]
fn test_acvp_keygen() {
    let v = parse(ACVP_KEYGEN);
    let tests = v["tests"].as_array().unwrap();
    assert_eq!(tests.len(), 25);
    for t in tests {
        let seed = hex_field(t, "seed");

        // Through `crate::ml_dsa_44`.
        let sk = PrivateKey::try_from(seed.as_slice()).unwrap();
        let pk = PublicKey::from(&sk).to_bytes();
        assert_eq!(
            sha256_hex(&pk),
            str_field(t, "pk_sha256"),
            "tcId {}",
            tc_id(t)
        );

        // The expanded key AWS-LC derives is byte-exact too.
        let kp = PqdsaKeyPair::from_seed(&ML_DSA_44_SIGNING, &seed).unwrap();
        let expanded = kp.private_key().as_raw_bytes().unwrap();
        assert_eq!(expanded.as_ref().len(), EXPANDED_SK_LENGTH);
        assert_eq!(
            sha256_hex(expanded.as_ref()),
            str_field(t, "sk_sha256"),
            "tcId {}",
            tc_id(t)
        );

        // libcrux agrees.
        let lkp = libcrux44::generate_key_pair(seed_array(&seed));
        assert_eq!(lkp.verification_key.as_slice(), pk.as_slice());
        assert_eq!(lkp.signing_key.as_slice(), expanded.as_ref());
    }
}

#[test]
fn test_acvp_siggen() {
    let v = parse(ACVP_SIGGEN);
    let tests = v["tests"].as_array().unwrap();
    let (mut deterministic, mut hedged, mut aws_lc_checked) = (0, 0, 0);
    for t in tests {
        let id = tc_id(t);
        let (msg, ctx, pk) = (
            hex_field(t, "message"),
            hex_field(t, "context"),
            hex_field(t, "pk"),
        );
        let is_deterministic = t["deterministic"].as_bool().unwrap();
        assert_eq!(is_deterministic, t.get("rnd").is_none());
        if is_deterministic {
            deterministic += 1;
        } else {
            hedged += 1;
        }

        // libcrux reproduces the NIST signature byte-for-byte (deterministic, or hedged with the
        // given rnd).
        let sk = libcrux_signing_key(&hex_field(t, "sk"));
        let sig = libcrux_sign(&sk, &msg, &ctx, rnd_or_zero(t, "rnd"))
            .unwrap_or_else(|| panic!("libcrux failed to sign tcId {}", id));
        assert_eq!(
            sha256_hex(&sig),
            str_field(t, "signature_sha256"),
            "tcId {}",
            id
        );
        // ... so `sig` *is* the expected signature, which must verify.
        assert!(libcrux_verify(&pk, &msg, &ctx, &sig), "tcId {}", id);
        if ctx.is_empty() {
            assert!(aptos_verify(&pk, &msg, &sig), "tcId {}", id);
            aws_lc_checked += 1;
        }
    }
    assert!(deterministic >= 4 && hedged >= 4);
    // Both groups (deterministic and hedged) have an empty-context case.
    assert_eq!(aws_lc_checked, 2);
}

#[test]
fn test_acvp_sigver() {
    let v = parse(ACVP_SIGVER);
    let tests = v["tests"].as_array().unwrap();
    let (mut passed, mut failed, mut aws_lc_checked) = (0, 0, 0);
    for t in tests {
        let id = tc_id(t);
        let expected = t["testPassed"].as_bool().unwrap();
        let (pk, msg, ctx, sig) = (
            hex_field(t, "pk"),
            hex_field(t, "message"),
            hex_field(t, "context"),
            hex_field(t, "signature"),
        );
        if expected {
            passed += 1;
        } else {
            failed += 1;
        }

        assert_eq!(
            libcrux_verify(&pk, &msg, &ctx, &sig),
            expected,
            "libcrux, tcId {} ({})",
            id,
            str_field(t, "reason")
        );
        if ctx.is_empty() {
            assert_eq!(
                aptos_verify(&pk, &msg, &sig),
                expected,
                "ml_dsa_44, tcId {} ({})",
                id,
                str_field(t, "reason")
            );
            aws_lc_checked += 1;
        }
    }
    assert!(passed >= 1 && failed >= 4);
    assert_eq!(aws_lc_checked, 2);
}

////////////////
// Wycheproof //
////////////////

#[test]
fn test_wycheproof_verify() {
    let v = parse(WYCHEPROOF_VERIFY);
    let (mut total, mut valid, mut aws_lc_checked) = (0, 0, 0);
    for g in v["testGroups"].as_array().unwrap() {
        let pk = hex_field(g, "publicKey");
        for t in g["tests"].as_array().unwrap() {
            let id = tc_id(t);
            let comment = str_field(t, "comment");
            let expected = match str_field(t, "result") {
                "valid" => true,
                "invalid" => false,
                other => panic!("unexpected result {} in tcId {}", other, id),
            };
            let (msg, ctx, sig) = (
                hex_field(t, "msg"),
                opt_hex_field(t, "ctx"),
                hex_field(t, "sig"),
            );
            total += 1;
            valid += expected as usize;

            // libcrux handles contexts (and rejects ones longer than 255 bytes).
            assert_eq!(
                libcrux_verify(&pk, &msg, &ctx, &sig),
                expected,
                "libcrux, tcId {} ({})",
                id,
                comment
            );

            // aws-lc-rs can only express the empty context.
            if !ctx.is_empty() {
                continue;
            }
            aws_lc_checked += 1;
            assert_eq!(
                aptos_verify(&pk, &msg, &sig),
                expected,
                "ml_dsa_44, tcId {} ({})",
                id,
                comment
            );
            // AWS-LC itself also rejects wrong-length keys/signatures (not only our wrapper).
            assert_eq!(
                aws_lc_verify(&pk, &msg, &sig),
                expected,
                "aws-lc-rs, tcId {} ({})",
                id,
                comment
            );
        }
    }
    assert_eq!(total, 88);
    assert!(valid > 0 && valid < total);
    // Everything but the 7 non-empty-context cases.
    assert_eq!(aws_lc_checked, total - 7);
}

#[test]
fn test_wycheproof_sign_seed() {
    let v = parse(WYCHEPROOF_SIGN_SEED);
    let (mut signed, mut aws_lc_checked, mut bad_seeds) = (0, 0, 0);
    for g in v["testGroups"].as_array().unwrap() {
        let seed = hex_field(g, "privateSeed");
        let tests = g["tests"].as_array().unwrap();

        if seed.len() != PRIVATE_KEY_LENGTH {
            // Wrong-length seeds are rejected by our deserialization and by AWS-LC.
            assert!(tests.iter().all(|t| t["result"] == "invalid"));
            assert!(PrivateKey::try_from(seed.as_slice()).is_err());
            assert!(PqdsaKeyPair::from_seed(&ML_DSA_44_SIGNING, &seed).is_err());
            bad_seeds += 1;
            continue;
        }

        // Key generation from the seed: AWS-LC (via `crate::ml_dsa_44`) and libcrux agree with
        // the vector.
        let sk = PrivateKey::try_from(seed.as_slice()).unwrap();
        let pk = PublicKey::from(&sk).to_bytes();
        assert_eq!(sha256_hex(&pk), str_field(g, "pk_sha256"));
        let lkp = libcrux44::generate_key_pair(seed_array(&seed));
        assert_eq!(lkp.verification_key.as_slice(), pk.as_slice());

        for t in tests {
            let id = tc_id(t);
            let comment = str_field(t, "comment");
            let (msg, ctx) = (hex_field(t, "msg"), opt_hex_field(t, "ctx"));
            let libcrux_sig = libcrux_sign(&lkp.signing_key, &msg, &ctx, rnd_or_zero(t, "rnd"));

            match str_field(t, "result") {
                "invalid" => {
                    // E.g., a context longer than 255 bytes.
                    assert!(libcrux_sig.is_none(), "tcId {} ({})", id, comment);
                },
                "valid" => {
                    // libcrux reproduces the expected signature byte-for-byte...
                    let sig = libcrux_sig
                        .unwrap_or_else(|| panic!("libcrux failed on tcId {} ({})", id, comment));
                    assert_eq!(
                        sha256_hex(&sig),
                        str_field(t, "sig_sha256"),
                        "tcId {} ({})",
                        id,
                        comment
                    );
                    assert!(libcrux_verify(&pk, &msg, &ctx, &sig));
                    signed += 1;

                    if ctx.is_empty() {
                        // ... which verifies under `crate::ml_dsa_44`, and so does a fresh
                        // (hedged) AWS-LC signature, which libcrux accepts too.
                        assert!(aptos_verify(&pk, &msg, &sig), "tcId {} ({})", id, comment);
                        let ours = <PrivateKey as SigningKey>::sign_arbitrary_message(&sk, &msg);
                        assert!(aptos_verify(&pk, &msg, &ours.to_bytes()));
                        assert!(libcrux_verify(&pk, &msg, b"", &ours.to_bytes()));
                        aws_lc_checked += 1;
                    }
                },
                other => panic!("unexpected result {} in tcId {}", other, id),
            }
        }
    }
    assert_eq!(bad_seeds, 3);
    assert!(signed >= 70, "only {} signing vectors", signed);
    assert!(
        aws_lc_checked >= 70,
        "only {} aws-lc-rs checks",
        aws_lc_checked
    );
}

///////////////////////////////////////
// Differential: AWS-LC vs. libcrux //
///////////////////////////////////////

/// Returns mutated copies of `sig` that differ from it in at least one byte: random bit flips
/// in each region, targeted out-of-range `z` coefficients, and hint-section tweaks (counts,
/// order, padding).
fn mutate_signature(sig: &[u8; SIGNATURE_LENGTH], rng: &mut StdRng) -> Vec<Vec<u8>> {
    let hints = C_TILDE_LENGTH + Z_LENGTH; // offset of the hint section (ω + k bytes)
    let counts = hints + OMEGA; // offset of the k cumulative hint counts
    let mut out = vec![];

    // Random single-bit flips in c̃, z, the hint indices and the hint counts.
    for (start, end) in [
        (0, C_TILDE_LENGTH),
        (C_TILDE_LENGTH, hints),
        (hints, counts),
        (counts, SIGNATURE_LENGTH),
    ] {
        for _ in 0..2 {
            let mut m = sig.to_vec();
            m[rng.gen_range(start, end)] ^= 1 << rng.gen_range(0, 8);
            out.push(m);
        }
    }

    // z[0][0] encoded as 0 (i.e., z = γ1) and as 2^18 - 1 (i.e., z = -γ1 + 1): both violate
    // ‖z‖∞ < γ1 - β. Coefficients are 18-bit little-endian packed.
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

    // Hint counts: bump one, exceed ω, make them decrease.
    let mut m = sig.to_vec();
    let j = counts + rng.gen_range(0, K);
    m[j] = m[j].wrapping_add(1);
    out.push(m);
    let mut m = sig.to_vec();
    m[SIGNATURE_LENGTH - 1] = (OMEGA + 1) as u8;
    out.push(m);
    let mut m = sig.to_vec();
    m[counts] = m[SIGNATURE_LENGTH - 1].wrapping_add(1);
    out.push(m);

    // Hint indices: swap the first two (breaks the strictly-increasing order), duplicate the
    // first one, and set a padding slot (after the last used index) to a non-zero value.
    let used = sig[SIGNATURE_LENGTH - 1] as usize;
    if used >= 2 {
        let mut m = sig.to_vec();
        m.swap(hints, hints + 1);
        out.push(m);
        let mut m = sig.to_vec();
        m[hints + 1] = m[hints];
        out.push(m);
    }
    if used < OMEGA {
        let mut m = sig.to_vec();
        m[hints + OMEGA - 1] = 0xFF;
        out.push(m);
    }

    out.retain(|m| m[..] != sig[..]);
    out
}

#[test]
fn test_differential_against_libcrux() {
    // Fixed RNG seed so that any failure is reproducible.
    let mut rng = StdRng::seed_from_u64(0x4D4C_2D44_5341_3434);
    let (mut sigs, mut mutants) = (0, 0);

    for i in 0..24 {
        let sk = PrivateKey::generate(&mut rng);
        let seed = seed_array(&sk.to_bytes());
        let pk = PublicKey::from(&sk);
        let pk_bytes = pk.to_bytes();

        // Key generation agrees.
        let lkp = libcrux44::generate_key_pair(seed);
        assert_eq!(lkp.verification_key.as_slice(), pk_bytes.as_slice());

        let mut msg = vec![0u8; [0, 1, 32, 100, 1000][i % 5]];
        rng.fill_bytes(&mut msg);

        // AWS-LC (hedged) and libcrux (deterministic and hedged) signatures.
        let aws_sig = <PrivateKey as SigningKey>::sign_arbitrary_message(&sk, &msg);
        let mut rnd = [0u8; 32];
        rng.fill_bytes(&mut rnd);
        let candidates: Vec<[u8; SIGNATURE_LENGTH]> = vec![
            *aws_sig.0,
            libcrux_sign(&lkp.signing_key, &msg, b"", [0u8; 32]).unwrap(),
            libcrux_sign(&lkp.signing_key, &msg, b"", rnd).unwrap(),
        ];

        for sig in &candidates {
            // Signatures produced by either implementation verify under both.
            assert!(aptos_verify(&pk_bytes, &msg, sig));
            assert!(libcrux_verify(&pk_bytes, &msg, b"", sig));
            sigs += 1;

            // Mutated signatures: the implementations agree, and reject (strong
            // unforgeability: no other encoding of a valid signature is accepted).
            for m in mutate_signature(sig, &mut rng) {
                let aws = aptos_verify(&pk_bytes, &msg, &m);
                let lib = libcrux_verify(&pk_bytes, &msg, b"", &m);
                assert_eq!(aws, lib, "disagreement on a mutated signature");
                assert!(!aws, "mutated signature accepted");
                mutants += 1;
            }

            // A different message or public key is rejected by both.
            let mut other_msg = msg.clone();
            other_msg.push(0);
            assert!(!aptos_verify(&pk_bytes, &other_msg, sig));
            assert!(!libcrux_verify(&pk_bytes, &other_msg, b"", sig));
            let mut other_pk = pk_bytes.clone();
            other_pk[rng.gen_range(0, PUBLIC_KEY_LENGTH)] ^= 1 << rng.gen_range(0, 8);
            assert!(!aptos_verify(&other_pk, &msg, sig));
            assert!(!libcrux_verify(&other_pk, &msg, b"", sig));
        }

        // Non-empty contexts are not something `crate::ml_dsa_44` can produce: a libcrux
        // signature under a non-empty context must not verify under it.
        let ctx_sig = libcrux_sign(&lkp.signing_key, &msg, b"ctx", [0u8; 32]).unwrap();
        assert!(!aptos_verify(&pk_bytes, &msg, &ctx_sig));
    }
    assert_eq!(sigs, 24 * 3);
    assert!(mutants > sigs * 10, "only {} mutants", mutants);
}
