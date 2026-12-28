// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! `aptos account upgrade-to-post-quantum`, and signing with a profile for the post-quantum
//! account that it upgrades an Ed25519 account to.
//!
//! The tests save profiles to `.aptos/config.yaml` in the current directory, as `aptos init`
//! does, each under a name of its own.

use super::single_key_account::{generate_key, run, try_run};
use crate::smoke_test_environment::SwarmBuilder;
use aptos_cli_common::HybridPrivateKey;
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey, ValidCryptoMaterialStringExt};
use aptos_forge::{AptosPublicInfo, Swarm};
use aptos_types::{
    on_chain_config::{FeatureFlag, Features},
    transaction::authenticator::AuthenticationKey,
};
use move_core_types::account_address::AccountAddress;
use std::sync::Arc;
use tempfile::TempDir;

const TRANSFER_AMOUNT: u64 = 100;

/// An Ed25519 account that the tests upgrade.
struct Ed25519Account {
    address: AccountAddress,
    /// The file with the Ed25519 private key.
    key_file: String,
    /// The authentication key of the account once upgraded.
    upgraded_auth_key: AuthenticationKey,
}

// `--local` simulation blocks on tasks that it spawns, so it needs worker threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_upgrade_ed25519_account_to_post_quantum() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let account = fund_ed25519_account(&mut info, &key_dir).await;
    let address = account.address;
    orderless_upgrade_needs_account_resource(&info, &account).await;

    let profile = format!("upgrade-{}", address.short_str_lossless());
    run(&init_args(&info, &account.key_file, &profile)).await;
    let upgrade = format!("account upgrade-to-post-quantum --profile {profile} --assume-yes");
    let summary = run(&upgrade).await;
    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    assert_eq!(auth_key(&info, address).await, account.upgraded_auth_key);

    // The Ed25519 key alone no longer signs for the account.
    let ed25519_signer = format!(
        "--private-key-file {} --sender-account {address} --url {}",
        account.key_file,
        info.url()
    );
    let ed25519_transfer = transfer_args(&ed25519_signer);
    try_run(&ed25519_transfer)
        .await
        .expect_err(&ed25519_transfer);
    sign_on_every_path(&info, &format!("--profile {profile}")).await;

    already_upgraded_account_is_left_as_it_is(&info, &account).await;

    // `aptos init` with the Ed25519 key sets up a profile that signs with both keys.
    let imported = format!("{profile}-import");
    run(&init_args(&info, &account.key_file, &imported)).await;
    let summary = run(&transfer_args(&format!("--profile {imported}"))).await;
    assert_eq!(summary["success"], true, "{summary}");
}

#[tokio::test]
async fn test_upgrade_to_post_quantum_refused_while_slh_dsa_disabled() {
    let flag = FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE;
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
    let account = fund_ed25519_account(&mut info, &key_dir).await;
    let before = auth_key(&info, account.address).await;

    let args = key_file_upgrade_args(&info, &account);
    let error = try_run(&args).await.expect_err(&args);

    assert!(error.contains(&format!("{flag:?}")), "{error}");
    assert_eq!(auth_key(&info, account.address).await, before);
}

/// Generates an Ed25519 key pair with the CLI and funds its address, without creating its
/// `Account` resource, as for a stateless account (AIP-115).
async fn fund_ed25519_account(info: &mut AptosPublicInfo, key_dir: &TempDir) -> Ed25519Account {
    let key_file = key_dir.path().join("ed25519").display().to_string();
    generate_key("ed25519", &key_file).await;
    let encoded = std::fs::read_to_string(&key_file).unwrap();
    let ed25519_key = Ed25519PrivateKey::from_encoded_string(encoded.trim()).unwrap();
    let address = AuthenticationKey::ed25519(&ed25519_key.public_key()).account_address();
    info.mint(address, 10_000_000_000).await.unwrap();

    let hybrid_key = HybridPrivateKey::derive(&ed25519_key).unwrap();
    Ed25519Account {
        address,
        key_file,
        upgraded_auth_key: hybrid_key.public_key().authentication_key(),
    }
}

/// Has the CLI refuse to upgrade `account`, which has no `Account` resource yet, in an
/// orderless transaction, which could not create the resource, without submitting it.
async fn orderless_upgrade_needs_account_resource(
    info: &AptosPublicInfo,
    account: &Ed25519Account,
) {
    let before = auth_key(info, account.address).await;
    let args = format!(
        "{} --replay-protection-type nonce",
        key_file_upgrade_args(info, account)
    );
    let error = try_run(&args).await.expect_err(&args);
    assert!(error.contains("--replay-protection-type seqnum"), "{error}");
    assert_eq!(auth_key(info, account.address).await, before);
}

/// Has the CLI upgrade the upgraded `account` again, which leaves it as it is.
async fn already_upgraded_account_is_left_as_it_is(
    info: &AptosPublicInfo,
    account: &Ed25519Account,
) {
    let address = account.address;
    let before = sequence_number(info, address).await;
    let summary = run(&key_file_upgrade_args(info, account)).await;
    assert!(summary["transaction"].is_null(), "{summary}");
    let message = summary["message"].as_str().unwrap();
    assert!(message.contains("already upgraded"), "{summary}");
    assert!(
        message.contains(&format!("--account {address}")),
        "{summary}"
    );
    assert_eq!(sequence_number(info, address).await, before);
    assert_eq!(auth_key(info, address).await, account.upgraded_auth_key);
}

/// Has the CLI sign transfers with `signer` on every simulation and submission path.
async fn sign_on_every_path(info: &AptosPublicInfo, signer: &str) {
    let recipient = AccountAddress::random();
    let signer = format!("{signer} --assume-yes");
    let transfer = format!(
        "--function-id 0x1::aptos_account::transfer --args address:{recipient} u64:{TRANSFER_AMOUNT} {signer}"
    );
    for simulation in ["move simulate", "move simulate --local", "move run --local"] {
        let summary = run(&format!("{simulation} {transfer}")).await;
        assert_eq!(summary["success"], true, "{simulation}: {summary}");
    }
    let account_transfer =
        format!("account transfer --account {recipient} --amount {TRANSFER_AMOUNT} {signer}");
    let submissions = [
        format!("move run {transfer}"),
        account_transfer.clone(),
        format!("{account_transfer} --replay-protection-type nonce"),
    ];
    for submission in &submissions {
        let summary = run(submission).await;
        assert_eq!(summary["success"], true, "`aptos {submission}`: {summary}");
    }
    let balance = info.client().view_apt_account_balance(recipient).await;
    let expected = submissions.len() as u64 * TRANSFER_AMOUNT;
    assert_eq!(balance.unwrap().into_inner(), expected);
}

/// The arguments of `aptos init` that save profile `profile` with the key in `key_file`.
fn init_args(info: &AptosPublicInfo, key_file: &str, profile: &str) -> String {
    format!(
        "init --network custom --rest-url {} --skip-faucet --private-key-file {key_file} \
         --profile {profile} --assume-yes",
        info.url()
    )
}

/// The arguments of `aptos account upgrade-to-post-quantum` with `account`'s key file.
fn key_file_upgrade_args(info: &AptosPublicInfo, account: &Ed25519Account) -> String {
    format!(
        "account upgrade-to-post-quantum --private-key-file {} --url {} --assume-yes",
        account.key_file,
        info.url()
    )
}

/// The arguments of a transfer signed with `signer`.
fn transfer_args(signer: &str) -> String {
    format!(
        "account transfer --account {} --amount {TRANSFER_AMOUNT} {signer} --assume-yes",
        AccountAddress::random()
    )
}

async fn auth_key(info: &AptosPublicInfo, address: AccountAddress) -> AuthenticationKey {
    let account = info.client().get_account(address).await.unwrap();
    account.into_inner().authentication_key
}

async fn sequence_number(info: &AptosPublicInfo, address: AccountAddress) -> u64 {
    let account = info.client().get_account(address).await.unwrap();
    account.into_inner().sequence_number
}
