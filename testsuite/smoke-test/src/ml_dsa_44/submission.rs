// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Submitting a transfer and checking the gate: it commits with the feature enabled, and is
//! rejected with FEATURE_UNDER_GATING with it disabled.

use aptos_forge::{LocalSwarm, Swarm};
use aptos_logger::{debug, info};
use aptos_rest_client::Client;
use aptos_types::transaction::SignedTransaction;

/// Submits `signed_txn` and asserts that it commits successfully if the feature is enabled, or
/// that it is rejected with FEATURE_UNDER_GATING if it is disabled.
pub(super) async fn submit_and_check(
    swarm: &LocalSwarm,
    signed_txn: &SignedTransaction,
    enable_feature: bool,
    account_kind: &str,
) {
    info!(
        "Submitting ML-DSA-44 {} transaction (feature enabled: {})",
        account_kind, enable_feature
    );
    let client = swarm.aptos_public_info().client().clone();
    if enable_feature {
        assert_committed(&client, signed_txn, account_kind).await;
    } else {
        assert_rejected(&client, signed_txn, account_kind).await;
    }
}

async fn assert_committed(client: &Client, signed_txn: &SignedTransaction, account_kind: &str) {
    // Submit and wait over BCS: the REST client cannot decode the JSON form of SingleKey /
    // MultiKey transactions (the same holds for SLH-DSA), so `submit_and_wait` would fail
    // even though the transaction commits. This still fails unless the transaction commits
    // with a success status.
    let result = client.submit_and_wait_bcs(signed_txn).await;
    debug!("result={:?}", result);
    if let Err(e) = result {
        panic!(
            "ML-DSA-44 {} transaction should have committed when feature is enabled, but got error: {:?}",
            account_kind, e
        );
    }
}

async fn assert_rejected(client: &Client, signed_txn: &SignedTransaction, account_kind: &str) {
    let result = client
        .submit_without_deserializing_response(signed_txn)
        .await;
    debug!("result={:?}", result);
    let error = match result {
        Ok(_) => panic!(
            "ML-DSA-44 {} transaction should have failed with FEATURE_UNDER_GATING when feature is disabled",
            account_kind
        ),
        Err(error) => error,
    };
    let error_msg = format!("{:?}", error);
    assert!(
        error_msg.contains("FEATURE_UNDER_GATING"),
        "Expected FEATURE_UNDER_GATING error for the {} transaction, but got: {:?}",
        account_kind,
        error
    );
}
