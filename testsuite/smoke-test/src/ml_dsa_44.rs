// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::smoke_test_environment::SwarmBuilder;
use aptos_cached_packages::aptos_stdlib;
use aptos_crypto::{
    ed25519::{Ed25519PrivateKey, Ed25519PublicKey},
    ml_dsa_44,
    traits::{SigningKey, Uniform},
};
use aptos_forge::{AptosPublicInfo, LocalSwarm, Swarm};
use aptos_logger::{debug, info};
use aptos_types::{
    account_address::AccountAddress,
    on_chain_config::{FeatureFlag, Features},
    transaction::{
        authenticator::{
            AccountAuthenticator, AnyPublicKey, AnySignature, AuthenticationKey, MultiKey,
            MultiKeyAuthenticator,
        },
        RawTransaction, SignedTransaction,
    },
};
use rand::rngs::OsRng;
use std::sync::Arc;

const TRANSFER_AMOUNT: u64 = 1_000_000;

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
    let ml_dsa_pk = ml_dsa_44::PublicKey::from(&ml_dsa_sk);
    let ed25519_sk = Ed25519PrivateKey::generate(&mut rng);
    let ed25519_pk = Ed25519PublicKey::from(&ed25519_sk);

    // Create a recipient account
    let recipient = info
        .create_and_fund_user_account(20_000_000_000)
        .await
        .unwrap();

    // 1. SingleKey ML-DSA-44 account
    info.sync_root_account_sequence_number().await;
    let single_key_address = info
        .create_user_account_with_any_key(&AnyPublicKey::ml_dsa_44(ml_dsa_pk.clone()))
        .await
        .unwrap();
    info!(
        "ML-DSA-44 SingleKey account address: {}",
        single_key_address.to_hex_literal()
    );
    info.mint(single_key_address, 10_000_000_000).await.unwrap();

    let raw_txn = transfer_txn(&info, single_key_address, recipient.address());
    let signed_txn = raw_txn
        .sign_ml_dsa_44(&ml_dsa_sk, ml_dsa_pk.clone())
        .unwrap()
        .into_inner();
    submit_and_check(&swarm, &signed_txn, enable_feature, "SingleKey").await;

    // 2. MultiKey 2-of-2 [Ed25519, ML-DSA-44] account
    let multi_key = MultiKey::new(
        vec![
            AnyPublicKey::ed25519(ed25519_pk),
            AnyPublicKey::ml_dsa_44(ml_dsa_pk),
        ],
        2,
    )
    .unwrap();
    let multi_key_address = AuthenticationKey::multi_key(multi_key.clone()).account_address();
    info!(
        "ML-DSA-44 MultiKey account address: {}",
        multi_key_address.to_hex_literal()
    );
    info.sync_root_account_sequence_number().await;
    let create_account_txn =
        info.root_account()
            .sign_with_transaction_builder(info.transaction_factory().payload(
                aptos_stdlib::aptos_account_create_account(multi_key_address),
            ));
    info.client()
        .submit_and_wait(&create_account_txn)
        .await
        .unwrap();
    info.mint(multi_key_address, 10_000_000_000).await.unwrap();

    let raw_txn = transfer_txn(&info, multi_key_address, recipient.address());
    let authenticator = AccountAuthenticator::multi_key(
        MultiKeyAuthenticator::new(multi_key, vec![
            (0, AnySignature::ed25519(ed25519_sk.sign(&raw_txn).unwrap())),
            (
                1,
                AnySignature::ml_dsa_44(ml_dsa_sk.sign(&raw_txn).unwrap()),
            ),
        ])
        .unwrap(),
    );
    let signed_txn = SignedTransaction::new_single_sender(raw_txn, authenticator);
    signed_txn
        .verify_signature()
        .expect("MultiKey signature must verify locally");
    submit_and_check(&swarm, &signed_txn, enable_feature, "MultiKey").await;

    // Only the two ML-DSA-44 transfers can have moved funds to the recipient.
    let expected_balance = if enable_feature {
        20_000_000_000 + 2 * TRANSFER_AMOUNT
    } else {
        20_000_000_000
    };
    let balance = info
        .client()
        .view_apt_account_balance(recipient.address())
        .await
        .unwrap()
        .into_inner();
    assert_eq!(balance, expected_balance);
}

fn transfer_txn(
    info: &AptosPublicInfo,
    sender: AccountAddress,
    recipient: AccountAddress,
) -> RawTransaction {
    info.transaction_factory()
        .payload(aptos_stdlib::aptos_coin_transfer(
            recipient,
            TRANSFER_AMOUNT,
        ))
        .sender(sender)
        .sequence_number(0)
        .build()
}

/// Submits `signed_txn` and asserts that it commits successfully if the feature is enabled, or
/// that it is rejected with FEATURE_UNDER_GATING if it is disabled.
async fn submit_and_check(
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
    } else {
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
}

async fn setup_local_net(enable_ml_dsa_44: bool) -> (LocalSwarm, AptosPublicInfo) {
    let (swarm, mut _cli, _faucet) = SwarmBuilder::new_local(1)
        .with_init_genesis_config(Arc::new(move |conf| {
            let mut features = Features::default();
            if enable_ml_dsa_44 {
                features.enable(FeatureFlag::ML_DSA_44_SIGNATURE);
            } else {
                features.disable(FeatureFlag::ML_DSA_44_SIGNATURE);
            }
            conf.initial_features_override = Some(features);
        }))
        .with_aptos()
        .build_with_cli(0)
        .await;

    let info = swarm.aptos_public_info();
    (swarm, info)
}
