// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! How the API shows the transactions: the golden file, and the ML-DSA-44 JSON.

use aptos_api_test_context::TestContext;
use aptos_sdk::types::transaction::SignedTransaction;
use serde_json::Value;

/// Records in the golden file the signature of the transaction at `current_ledger_version + 2`.
///
/// Like the SLH-DSA suite's golden, this captures an earlier Ed25519-signed transaction, and
/// ML-DSA-44 signing is randomized, so the tests also check how the API renders the ML-DSA-44
/// transaction with `api_signature`.
pub(super) async fn check_golden_signature(context: &mut TestContext, current_ledger_version: u64) {
    let txns = context
        .get(&format!(
            "/transactions?start={}&limit=1",
            current_ledger_version + 2
        ))
        .await;
    context.check_golden_output(txns[0]["signature"].clone());
}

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
