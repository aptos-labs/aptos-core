// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Cross-SDK signed-transaction vectors for ML-DSA-44 (FIPS 204).
//!
//! `test_vectors/ml_dsa_44_signed_txn_vectors.json` is produced by this file, to be shipped
//! verbatim in the SDKs (mirroring `slh_dsa_sha2_128s_signed_txn_vectors.json`). It pins, for a
//! fixed transaction, the exact bytes of: the BCS `RawTransaction`, the signing message (domain
//! separator prefix + BCS), the deterministic ML-DSA-44 signature, the BCS `SignedTransaction`,
//! and the committed transaction hash, for a single-sender, a fee-payer and a MultiKey case.
//!
//! `aptos_crypto::ml_dsa_44` signing is *randomized* (fresh randomness per signature), so the
//! vector signatures are computed with mldsa-native, the backend of `aptos_crypto::ml_dsa_44`,
//! called through `aptos-mldsa-native` (a test-only dependency here) in FIPS 204's deterministic
//! variant (`rnd = 0^32`) over the exact signing messages, and are checked to verify under
//! `aptos_crypto::ml_dsa_44`.
//!
//! Regenerate (only when intentionally changing the vectors):
//! `UPDATE_ML_DSA_44_TXN_VECTORS=1 cargo test -p aptos-types --lib ml_dsa_44_signed_transaction_vectors_match`

mod deterministic_signing;
mod document;
mod fee_payer;
mod keys;
mod multi_key;
mod randomized_signing;
mod single_sender;
mod transfer;
mod verification;

use serde_json::Value;

const VECTOR_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/test_vectors/ml_dsa_44_signed_txn_vectors.json"
);

fn h(bytes: impl AsRef<[u8]>) -> String {
    hex::encode(bytes)
}

fn load_vectors() -> Value {
    serde_json::from_str(&std::fs::read_to_string(VECTOR_PATH).expect("vector file must exist"))
        .expect("vector file must be valid JSON")
}

fn hex_field(v: &Value, key: &str) -> Vec<u8> {
    hex::decode(
        v[key]
            .as_str()
            .unwrap_or_else(|| panic!("missing field {key}")),
    )
    .unwrap_or_else(|_| panic!("field {key} must be hex"))
}

#[test]
fn ml_dsa_44_signed_transaction_vectors_match() {
    let generated = document::generate();
    if std::env::var("UPDATE_ML_DSA_44_TXN_VECTORS").is_ok() {
        let mut out = serde_json::to_string_pretty(&generated).unwrap();
        out.push('\n');
        std::fs::write(VECTOR_PATH, out).expect("write vectors");
    }
    assert_eq!(
        load_vectors(),
        generated,
        "signed-transaction vectors changed; if intentional, regenerate with UPDATE_ML_DSA_44_TXN_VECTORS=1 and re-sync all SDKs"
    );
}
