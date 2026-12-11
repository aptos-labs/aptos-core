// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Submitting the ML-DSA-44 transfer over BCS, and checking that it commits and moves the funds.

use aptos_api_test_context::TestContext;
use aptos_sdk::types::{transaction::SignedTransaction, LocalAccount};

/// Submits `txn`, a transfer of 5 to `other`, commits it, and checks that `other` received it.
pub(super) async fn submit_transfer(
    context: &mut TestContext,
    txn: &SignedTransaction,
    other: &LocalAccount,
) {
    let balance_start = context.get_apt_balance(other.address()).await;
    let bcs_txn = bcs::to_bytes(txn).unwrap();
    context
        .expect_status_code(202)
        .post_bcs_txn("/transactions", bcs_txn)
        .await;
    context.commit_mempool_txns(1).await;
    assert_eq!(
        balance_start + 5,
        context.get_apt_balance(other.address()).await
    );
}
