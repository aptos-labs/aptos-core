// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! How the API shows a transaction's ML-DSA-44 public key and signature as JSON.

use aptos_api_test_context::TestContext;
use aptos_sdk::types::transaction::SignedTransaction;
use serde_json::Value;

/// The `signature` JSON of `txn`, fetched by hash.
pub(super) async fn api_signature(context: &TestContext, txn: &SignedTransaction) -> Value {
    let txn = context
        .get(&format!(
            "/transactions/by_hash/{}",
            txn.committed_hash().to_hex_literal()
        ))
        .await;
    txn["signature"].clone()
}

/// Asserts that `value` is the API's JSON for an ML-DSA-44 public key or signature with `bytes`.
pub(super) fn assert_ml_dsa_44_json(value: &Value, bytes: &[u8]) {
    assert_eq!(value["type"], "ml_dsa44", "unexpected JSON: {value}");
    assert_eq!(value["value"], format!("0x{}", hex::encode(bytes)));
}
