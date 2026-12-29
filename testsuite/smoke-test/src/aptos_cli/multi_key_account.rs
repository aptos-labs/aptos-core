// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! `aptos account rotate-key` to a MultiKey. The test saves profiles to `.aptos/config.yaml` in
//! the current directory, as `aptos init` does.

use super::single_key_account::{generate_key, run};
use crate::smoke_test_environment::SwarmBuilder;
use aptos_cli_common::{multi_key, AccountPublicKey};
use aptos_crypto::{ed25519::Ed25519PublicKey, ValidCryptoMaterialStringExt};
use aptos_forge::Swarm;
use aptos_types::transaction::authenticator::AuthenticationKey;
use move_core_types::account_address::AccountAddress;
use tempfile::TempDir;

/// Rotates an Ed25519 account, signed by its profile, to a 2-of-3 MultiKey of an Ed25519, an
/// SLH-DSA-SHA2-128s and an ML-DSA-44 key, of which the CLI holds the first and the last, and
/// has the saved profile sign a transfer.
#[tokio::test]
async fn test_rotate_to_2_of_3_multi_key_and_transfer() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let file = |name: &str| key_dir.path().join(name).display().to_string();
    let encoded = generate_key("ed25519", &file("ed25519")).await;
    let ed25519_key = Ed25519PublicKey::from_encoded_string(encoded.trim()).unwrap();
    info.create_user_account(&ed25519_key).await.unwrap();
    let address = AuthenticationKey::ed25519(&ed25519_key).account_address();
    info.mint(address, 10_000_000_000).await.unwrap();
    let profile = format!("multi-key-{}", address.short_str_lossless());
    run(&format!(
        "init --network custom --rest-url {} --skip-faucet --private-key-file {} \
         --profile {profile} --assume-yes",
        info.url(),
        file("ed25519")
    ))
    .await;

    let mut new_keys = Vec::new();
    for key_type in ["ed25519", "slh-dsa-sha2-128s", "ml-dsa-44"] {
        let public_key = generate_key(key_type, &file(&format!("new-{key_type}"))).await;
        new_keys.push(AccountPublicKey::from_aip_80_str(public_key.trim()).unwrap());
    }
    let new_key_args: String = new_keys
        .iter()
        .map(|key| format!(" --new-public-key {}", key.to_aip_80_string().unwrap()))
        .collect();
    let rotated = format!("{profile}-2-of-3");
    let summary = run(&format!(
        "account rotate-key --profile {profile}{new_key_args} --new-threshold 2 \
         --new-private-key-file {} --new-private-key-file {} --save-to-profile {rotated} \
         --assume-yes",
        file("new-ed25519"),
        file("new-ml-dsa-44")
    ))
    .await;

    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    let account = info.client().get_account(address).await.unwrap();
    let expected = AuthenticationKey::multi_key(multi_key(&new_keys, 2).unwrap());
    assert_eq!(account.into_inner().authentication_key, expected);
    let transfer = run(&format!(
        "account transfer --account {} --amount 100 --profile {rotated} --assume-yes",
        AccountAddress::random()
    ))
    .await;
    assert_eq!(transfer["success"], true, "{transfer}");
}
