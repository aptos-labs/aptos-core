// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{generate_key, run, try_run};
use crate::smoke_test_environment::SwarmBuilder;
use aptos_crypto::{
    ed25519::Ed25519PublicKey, ml_dsa_44, slh_dsa_sha2_128s, ValidCryptoMaterialStringExt,
};
use aptos_forge::{AptosPublicInfo, Swarm};
use aptos_types::{
    on_chain_config::{FeatureFlag, Features},
    transaction::authenticator::{AnyPublicKey, AuthenticationKey},
};
use move_core_types::account_address::AccountAddress;
use std::sync::Arc;
use tempfile::TempDir;

#[tokio::test]
async fn test_rotate_ed25519_to_slh_dsa_sha2_128s_and_back() {
    rotate_to_and_back("slh-dsa-sha2-128s", |encoded| {
        AnyPublicKey::slh_dsa_sha2_128s(
            slh_dsa_sha2_128s::PublicKey::from_encoded_string(encoded).unwrap(),
        )
    })
    .await
}

#[tokio::test]
async fn test_rotate_ed25519_to_ml_dsa_44_and_back() {
    rotate_to_and_back("ml-dsa-44", |encoded| {
        AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from_encoded_string(encoded).unwrap())
    })
    .await
}

#[tokio::test]
async fn test_rotate_to_slh_dsa_sha2_128s_refused_while_disabled() {
    refused_while_disabled(
        "slh-dsa-sha2-128s",
        FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE,
    )
    .await
}

#[tokio::test]
async fn test_rotate_to_ml_dsa_44_refused_while_disabled() {
    refused_while_disabled("ml-dsa-44", FeatureFlag::ML_DSA_44_SIGNATURE).await
}

/// Rotates an Ed25519 account to a `key_type` key and back to the Ed25519 key, and has
/// the CLI sign a transfer with each new key.
async fn rotate_to_and_back(key_type: &str, parse_public_key: fn(&str) -> AnyPublicKey) {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let (ed25519_key, address) = create_ed25519_account(&mut info, &key_dir).await;
    let new_key = key_file(&key_dir, key_type);
    let new_public_key = parse_public_key(&generate_key(key_type, &new_key).await);

    let summary = run(&rotate_args(&info, &ed25519_key, address, &new_key)).await;
    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    let message = summary["message"].as_str().unwrap();
    assert!(message.contains("lookup-address"), "{summary}");
    let new_auth_key = AuthenticationKey::any_key(new_public_key);
    assert_eq!(account(&info, address).await.0, new_auth_key);
    transfer(&info, &new_key, address).await;

    let summary = run(&rotate_args(&info, &new_key, address, &ed25519_key)).await;
    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    let ed25519_auth_key = AuthenticationKey::new(address.into_bytes());
    assert_eq!(account(&info, address).await.0, ed25519_auth_key);
    transfer(&info, &ed25519_key, address).await;
}

/// Has the CLI refuse to rotate an Ed25519 account to a `key_type` key while `flag` is
/// off, without submitting a transaction.
async fn refused_while_disabled(key_type: &str, flag: FeatureFlag) {
    let swarm = SwarmBuilder::new_local(1)
        .with_init_genesis_config(Arc::new(move |conf| {
            let mut features = Features::default();
            features.disable(flag);
            conf.initial_features_override = Some(features);
        }))
        .with_aptos()
        .build()
        .await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let (ed25519_key, address) = create_ed25519_account(&mut info, &key_dir).await;
    let new_key = key_file(&key_dir, key_type);
    generate_key(key_type, &new_key).await;

    let before = account(&info, address).await;
    let error = try_run(&rotate_args(&info, &ed25519_key, address, &new_key))
        .await
        .unwrap_err();
    assert!(error.contains(&format!("{flag:?}")), "{error}");
    assert_eq!(account(&info, address).await, before);
}

/// Generates an Ed25519 key pair with the CLI, then creates and funds its account.
/// Returns the private key file and the account address.
async fn create_ed25519_account(
    info: &mut AptosPublicInfo,
    key_dir: &TempDir,
) -> (String, AccountAddress) {
    let key_file = key_file(key_dir, "ed25519");
    let encoded_public_key = generate_key("ed25519", &key_file).await;
    let public_key = Ed25519PublicKey::from_encoded_string(&encoded_public_key).unwrap();
    info.create_user_account(&public_key).await.unwrap();
    let address = AuthenticationKey::ed25519(&public_key).account_address();
    info.mint(address, 10_000_000_000).await.unwrap();
    (key_file, address)
}

fn key_file(key_dir: &TempDir, name: &str) -> String {
    key_dir.path().join(name).display().to_string()
}

/// The arguments of `aptos account rotate-key` from the key in `current_key_file` to the
/// key in `new_key_file`.
fn rotate_args(
    info: &AptosPublicInfo,
    current_key_file: &str,
    address: AccountAddress,
    new_key_file: &str,
) -> String {
    format!(
        "account rotate-key --private-key-file {current_key_file} --sender-account {address} \
         --new-private-key-file {new_key_file} --skip-saving-profile --url {} --assume-yes",
        info.url()
    )
}

/// Transfers coins from `sender`, signed by the key in `key_file`.
async fn transfer(info: &AptosPublicInfo, key_file: &str, sender: AccountAddress) {
    let summary = run(&format!(
        "account transfer --account {} --amount 100 --private-key-file {key_file} \
         --sender-account {sender} --url {} --assume-yes",
        AccountAddress::random(),
        info.url()
    ))
    .await;
    assert_eq!(summary["success"], true, "{summary}");
}

/// The authentication key and sequence number of the account at `address`.
async fn account(info: &AptosPublicInfo, address: AccountAddress) -> (AuthenticationKey, u64) {
    let account = info
        .client()
        .get_account(address)
        .await
        .unwrap()
        .into_inner();
    (account.authentication_key, account.sequence_number)
}
