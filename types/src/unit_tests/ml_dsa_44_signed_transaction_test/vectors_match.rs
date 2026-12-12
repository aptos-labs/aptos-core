// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The generated vector document matches the checked-in vector file (or rewrites it on request).

use super::{document, load_vectors, VECTOR_PATH};

#[test]
fn ml_dsa_44_signed_transaction_vectors_match() {
    let generated = document::generate();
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
