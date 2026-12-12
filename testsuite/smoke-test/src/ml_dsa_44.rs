// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The ML_DSA_44_SIGNATURE gate on a local swarm, for a SingleKey ML-DSA-44 sender and a 2-of-2
//! MultiKey [Ed25519, ML-DSA-44] sender.

mod multi_key;
mod single_key;
mod submission;
mod swarm;
mod transfer;

use aptos_crypto::{ed25519::Ed25519PrivateKey, ml_dsa_44, traits::Uniform};
use multi_key::multi_key_transfer;
use rand::rngs::OsRng;
use single_key::single_key_transfer;
use submission::submit_and_check;
use swarm::setup_local_net;
use transfer::assert_recipient_balance;

#[tokio::test]
async fn test_ml_dsa_44_feature_disabled() {
    ml_dsa_44_scenario(false).await
}

#[tokio::test]
async fn test_ml_dsa_44_feature_enabled() {
    ml_dsa_44_scenario(true).await
}

/// Config the chain, then send a transfer from a SingleKey ML-DSA-44 account and from a 2-of-2
/// MultiKey [Ed25519, ML-DSA-44] account, and assert both commit (feature enabled) or are both
/// rejected with FEATURE_UNDER_GATING (feature disabled).
async fn ml_dsa_44_scenario(enable_feature: bool) {
    let (swarm, mut info) = setup_local_net(enable_feature).await;

    // Generate ML-DSA-44 and Ed25519 keypairs
    let mut rng = OsRng;
    let ml_dsa_sk = ml_dsa_44::PrivateKey::generate(&mut rng);
    let ed25519_sk = Ed25519PrivateKey::generate(&mut rng);

    // Create a recipient account
    let recipient = info
        .create_and_fund_user_account(20_000_000_000)
        .await
        .unwrap();

    let signed_txn = single_key_transfer(&mut info, &ml_dsa_sk, recipient.address()).await;
    submit_and_check(&swarm, &signed_txn, enable_feature, "SingleKey").await;

    let signed_txn =
        multi_key_transfer(&mut info, &ed25519_sk, &ml_dsa_sk, recipient.address()).await;
    submit_and_check(&swarm, &signed_txn, enable_feature, "MultiKey").await;

    assert_recipient_balance(&info, recipient.address(), enable_feature).await;
}
