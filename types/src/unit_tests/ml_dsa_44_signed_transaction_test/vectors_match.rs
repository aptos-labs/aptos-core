// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The generated vector document (notes, keys, and the three cases) matches the checked-in vector
//! file (or rewrites it on request).

use super::{
    ed25519_address, ed25519_and_ml_dsa_multi_key, ed25519_key, fee_payer::fee_payer_case, h,
    load_vectors, ml_dsa_address, ml_dsa_key, multi_key::multi_key_case,
    single_sender::single_sender_case, VECTOR_PATH,
};
use crate::transaction::authenticator::AuthenticationKey;
use aptos_crypto::{ed25519::Ed25519PublicKey, ml_dsa_44, ValidCryptoMaterialStringExt};
use serde_json::{json, Value};

#[test]
fn ml_dsa_44_signed_transaction_vectors_match() {
    let generated = generate();
    if std::env::var("UPDATE_ML_DSA_44_TXN_VECTORS").is_ok() {
        let mut out = serde_json::to_string_pretty(&generated).expect("serialize vectors");
        out.push('\n');
        std::fs::write(VECTOR_PATH, out).expect("write vectors");
    }
    assert_eq!(
        load_vectors(),
        generated,
        "signed-transaction vectors changed; if intentional, regenerate with UPDATE_ML_DSA_44_TXN_VECTORS=1 and re-sync all SDKs"
    );
}

/// The vector document: notes, keys, and the three cases.
fn generate() -> Value {
    json!({
        "scheme": "ml-dsa-44",
        "generated_by": "aptos-core types/src/unit_tests/ml_dsa_44_signed_transaction_test/",
        "notes": [
            "ML-DSA-44 signatures are FIPS 204 pure ML-DSA, empty context, deterministic variant (rnd = 32 zero bytes), over the Aptos signing message (signing_message_hex).",
            "Private keys are the 32-byte FIPS 204 key-generation seed; public keys (1312 bytes) and signatures (2420 bytes) are the raw FIPS 204 encodings.",
            "aptos-core's ML-DSA-44 signing is randomized (fresh randomness per signature). SDKs whose signing is randomized must still match every *_bcs_hex / signing_message_hex byte-for-byte when assembling with the vector signature, and must produce signatures that verify against the vector public key.",
            "BCS variant indices: AnyPublicKey::MlDsa44 = 6, AnySignature::MlDsa44 = 5.",
            "Ed25519 signatures are deterministic (RFC 8032)."
        ],
        "keys": keys(),
        "single_sender": single_sender_case(),
        "fee_payer": fee_payer_case(),
        "multi_key": multi_key_case(),
    })
}

fn keys() -> Value {
    let ml_sk = ml_dsa_key();
    let ml_pk = ml_dsa_44::PublicKey::from(&ml_sk);
    let ed_sk = ed25519_key();
    let ed_pk = Ed25519PublicKey::from(&ed_sk);
    let mk_addr = AuthenticationKey::multi_key(ed25519_and_ml_dsa_multi_key()).account_address();
    json!({
        "ml_dsa_seed_hex": h(ml_sk.to_bytes()),
        "ml_dsa_aip80_private_key": ml_sk.to_aip_80_string().unwrap(),
        "ml_dsa_public_key_hex": h(ml_pk.to_bytes()),
        "ml_dsa_address": format!("0x{}", ml_dsa_address().to_canonical_string()),
        "ed25519_private_key_hex": h(ed_sk.to_bytes()),
        "ed25519_public_key_hex": h(ed_pk.to_bytes()),
        "ed25519_address": format!("0x{}", ed25519_address().to_canonical_string()),
        "multi_key_address": format!("0x{}", mk_addr.to_canonical_string()),
    })
}
