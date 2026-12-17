// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{generate_key, run, try_run, PqKeyType, PQ_KEY_TYPES};
use crate::smoke_test_environment::SwarmBuilder;
use aptos_crypto::{ed25519::Ed25519PublicKey, ValidCryptoMaterialStringExt};
use aptos_forge::{AptosPublicInfo, Swarm};
use aptos_types::{on_chain_config::Features, transaction::authenticator::AuthenticationKey};
use move_core_types::account_address::AccountAddress;
use std::sync::Arc;
use tempfile::TempDir;

#[tokio::test]
async fn test_rotate_ed25519_to_pq_key_and_back() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    for key_type in &PQ_KEY_TYPES {
        rotate_to_and_back(&mut info, key_type).await;
    }
}

#[tokio::test]
async fn test_rotate_to_pq_key_refused_while_disabled() {
    let swarm = SwarmBuilder::new_local(1)
        .with_init_genesis_config(Arc::new(|conf| {
            let mut features = Features::default();
            for key_type in &PQ_KEY_TYPES {
                features.disable(key_type.flag);
            }
            conf.initial_features_override = Some(features);
        }))
        .with_aptos()
        .build()
        .await;
    let mut info = swarm.aptos_public_info();
    for key_type in &PQ_KEY_TYPES {
        refused_while_disabled(&mut info, key_type).await;
    }
}

/// Rotates a new Ed25519 account to a `key_type` key and back to the Ed25519 key, and
/// has the CLI sign a transfer with each new key.
async fn rotate_to_and_back(info: &mut AptosPublicInfo, key_type: &PqKeyType) {
    let to = format!("rotation to {}", key_type.name);
    let back = format!("rotation back from {}", key_type.name);
    let key_dir = TempDir::new().unwrap();
    let (ed25519_key, address) = create_ed25519_account(info, &key_dir).await;
    let new_key = key_file(&key_dir, key_type.name);
    let new_public_key = (key_type.parse_public_key)(&generate_key(key_type.name, &new_key).await);

    let summary = run(&rotate_args(info, &ed25519_key, address, &new_key)).await;
    assert_eq!(summary["transaction"]["success"], true, "{to}: {summary}");
    let new_auth_key = AuthenticationKey::any_key(new_public_key);
    assert_eq!(account(info, address).await.0, new_auth_key, "{to}");
    transfer(info, &new_key, address, &to).await;

    let summary = run(&rotate_args(info, &new_key, address, &ed25519_key)).await;
    assert_eq!(summary["transaction"]["success"], true, "{back}: {summary}");
    let ed25519_auth_key = AuthenticationKey::new(address.into_bytes());
    assert_eq!(account(info, address).await.0, ed25519_auth_key, "{back}");
    transfer(info, &ed25519_key, address, &back).await;
}

/// Has the CLI refuse to rotate a new Ed25519 account to a `key_type` key while its
/// flag is off, without submitting a transaction.
async fn refused_while_disabled(info: &mut AptosPublicInfo, key_type: &PqKeyType) {
    let (name, flag) = (key_type.name, key_type.flag);
    let key_dir = TempDir::new().unwrap();
    let (ed25519_key, address) = create_ed25519_account(info, &key_dir).await;
    let new_key = key_file(&key_dir, name);
    generate_key(name, &new_key).await;

    let before = account(info, address).await;
    let error = try_run(&rotate_args(info, &ed25519_key, address, &new_key))
        .await
        .expect_err(name);
    assert!(error.contains(&format!("{flag:?}")), "{name}: {error}");
    assert_eq!(account(info, address).await, before, "{name}");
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

/// Transfers coins from `sender`, signed by the key in `key_file`. `rotation` names the
/// rotation that the transfer follows, for failure messages.
async fn transfer(info: &AptosPublicInfo, key_file: &str, sender: AccountAddress, rotation: &str) {
    let summary = run(&format!(
        "account transfer --account {} --amount 100 --private-key-file {key_file} \
         --sender-account {sender} --url {} --assume-yes",
        AccountAddress::random(),
        info.url()
    ))
    .await;
    assert_eq!(
        summary["success"], true,
        "transfer after {rotation}: {summary}"
    );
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
