// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A SingleKey and a 1-of-1 MultiKey ML-DSA-44 account each transfer funds through the REST API.

mod multi_key;
mod single_key;

use aptos_api_test_context::TestContext;
use aptos_crypto::{ed25519::Ed25519PrivateKey, ml_dsa_44};
use aptos_sdk::types::{transaction::SignedTransaction, LocalAccount};
use aptos_types::{account_address::AccountAddress, on_chain_config::FeatureFlag};
use rand::{rngs::StdRng, SeedableRng};
use serde_json::Value;
use std::convert::TryInto;

/// Enables the ML-DSA-44 feature flag (it's feature-gated), then creates the recipient account.
async fn enable_ml_dsa_44_and_create_recipient(context: &mut TestContext) -> LocalAccount {
    context
        .enable_feature(FeatureFlag::ML_DSA_44_SIGNATURE as u64)
        .await;
    context.create_account().await
}

/// The ML-DSA-44 key pair generated from a fixed seed.
fn ml_dsa_44_key_pair() -> (ml_dsa_44::PrivateKey, ml_dsa_44::PublicKey) {
    let mut rng: StdRng = SeedableRng::from_seed([0; 32]);
    let private_key: ml_dsa_44::PrivateKey = aptos_crypto::Uniform::generate(&mut rng);
    let public_key = aptos_crypto::PrivateKey::public_key(&private_key);
    (private_key, public_key)
}

/// Creates and funds the sender account at `address`, then creates `other`.
async fn create_accounts(
    context: &mut TestContext,
    address: AccountAddress,
    other: &LocalAccount,
) -> LocalAccount {
    // NOTE: LocalAccount requires a private key, but we use a dummy Ed25519 key here as a
    // placeholder. This key is never used for actual authentication because:
    // 1. create_user_account() and mint_user_account() are signed by the root/faucet account
    // 2. The transfer transaction is re-signed with the actual ML-DSA-44 key
    let key_bytes =
        hex::decode("a38ba78b1a0fbfc55e2c5dfdedf48d1172283d0f7c59fd64c02d811130a2f4b2").unwrap();
    let ed25519_private_key: Ed25519PrivateKey = (&key_bytes[..]).try_into().unwrap();
    let account = LocalAccount::new(address, ed25519_private_key, 0);

    let txn0 = context.create_user_account(&account).await;
    context.commit_block(&[txn0]).await;
    let txn1 = context.mint_user_account(&account).await;
    context.commit_block(&[txn1]).await;
    let txn2 = context.create_user_account(other).await;
    context.commit_block(&[txn2]).await;
    account
}

/// Submits `txn`, a transfer of 5 to `other`, commits it, and checks that `other` received it.
async fn submit_transfer(context: &mut TestContext, txn: &SignedTransaction, other: &LocalAccount) {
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

/// The `signature` JSON of `txn`, fetched by hash.
async fn api_signature(context: &TestContext, txn: &SignedTransaction) -> Value {
    let txn = context
        .get(&format!(
            "/transactions/by_hash/{}",
            txn.committed_hash().to_hex_literal()
        ))
        .await;
    txn["signature"].clone()
}

/// Asserts that `value` is the API's JSON for an ML-DSA-44 public key or signature with `bytes`.
fn assert_ml_dsa_44_json(value: &Value, bytes: &[u8]) {
    assert_eq!(value["type"], "ml_dsa44", "unexpected JSON: {value}");
    assert_eq!(value["value"], format!("0x{}", hex::encode(bytes)));
}
