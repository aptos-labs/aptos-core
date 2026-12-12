// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Each vector transaction deserializes, verifies, and has the vector's committed hash.

use super::{hex_field, load_vectors};
use crate::transaction::SignedTransaction;

#[test]
fn ml_dsa_44_signed_transaction_vectors_deserialize_and_verify() {
    let v = load_vectors();
    for case in ["single_sender", "fee_payer", "multi_key"] {
        let bytes = hex_field(&v[case], "signed_txn_bcs_hex");
        let txn: SignedTransaction = bcs::from_bytes(&bytes).unwrap();
        txn.verify_signature()
            .unwrap_or_else(|e| panic!("{case} must verify: {e}"));
        assert_eq!(
            txn.committed_hash().to_hex_literal(),
            v[case]["committed_hash_hex"].as_str().unwrap()
        );
        // Re-serialization is canonical.
        assert_eq!(bcs::to_bytes(&txn).unwrap(), bytes);
    }
}
