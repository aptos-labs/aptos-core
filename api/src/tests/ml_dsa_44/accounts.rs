// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! The ML-DSA-44 key of the tests, and the accounts that the transfer moves funds between.

use aptos_api_test_context::TestContext;
use aptos_crypto::{ed25519::Ed25519PrivateKey, ml_dsa_44};
use aptos_sdk::types::LocalAccount;
use aptos_types::{account_address::AccountAddress, on_chain_config::FeatureFlag};
use rand::{rngs::StdRng, SeedableRng};
use std::convert::TryInto;

/// Enables the ML-DSA-44 feature flag (it's feature-gated), then creates the recipient account.
pub(super) async fn enable_ml_dsa_44_and_create_recipient(
    context: &mut TestContext,
) -> LocalAccount {
    context
        .enable_feature(FeatureFlag::ML_DSA_44_SIGNATURE as u64)
        .await;
    context.create_account().await
}

/// The ML-DSA-44 key pair generated from a fixed seed.
pub(super) fn ml_dsa_44_key_pair() -> (ml_dsa_44::PrivateKey, ml_dsa_44::PublicKey) {
    let mut rng: StdRng = SeedableRng::from_seed([0; 32]);
    let private_key: ml_dsa_44::PrivateKey = aptos_crypto::Uniform::generate(&mut rng);
    let public_key = aptos_crypto::PrivateKey::public_key(&private_key);
    (private_key, public_key)
}

/// Creates and funds the sender account at `address`, then creates `other`.
pub(super) async fn create_accounts(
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
