// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::smoke_test_environment::SwarmBuilder;
use aptos::Tool;
use aptos_crypto::{ml_dsa_44, slh_dsa_sha2_128s, ValidCryptoMaterialStringExt};
use aptos_forge::{AptosPublicInfo, Swarm};
use aptos_types::transaction::authenticator::{AnyPublicKey, AuthenticationKey};
use clap::Parser;
use move_core_types::account_address::AccountAddress;
use serde_json::Value;
use std::str::FromStr;
use tempfile::TempDir;

const TRANSFER_AMOUNT: u64 = 100;

// `--local` simulation blocks on tasks that it spawns, so it needs worker threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_slh_dsa_sha2_128s_account_transfer() {
    single_key_account_transfer("slh-dsa-sha2-128s", |encoded| {
        AnyPublicKey::slh_dsa_sha2_128s(
            slh_dsa_sha2_128s::PublicKey::from_encoded_string(encoded).unwrap(),
        )
    })
    .await
}

// `--local` simulation blocks on tasks that it spawns, so it needs worker threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_ml_dsa_44_account_transfer() {
    single_key_account_transfer("ml-dsa-44", |encoded| {
        AnyPublicKey::ml_dsa_44(ml_dsa_44::PublicKey::from_encoded_string(encoded).unwrap())
    })
    .await
}

/// Generates a `key_type` key with the CLI and has the CLI sign transfers from
/// its account with the key file, on every simulation and submission path.
async fn single_key_account_transfer(key_type: &str, parse_public_key: fn(&str) -> AnyPublicKey) {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let key_file = key_dir.path().join("key").display().to_string();
    let sender = create_account(&mut info, key_type, &key_file, parse_public_key).await;

    let recipient = AccountAddress::random();
    let signer = format!(
        "--private-key-file {key_file} --url {} --assume-yes",
        info.url()
    );
    let transfer = format!(
        "--function-id 0x1::aptos_account::transfer --args address:{recipient} u64:{TRANSFER_AMOUNT} {signer}"
    );
    for simulation in ["move simulate", "move simulate --local", "move run --local"] {
        let summary = run(&format!("{simulation} {transfer}")).await;
        assert_eq!(summary["success"], true, "{simulation}: {summary}");
    }
    let details = run(&format!("move simulate --show-details {transfer}")).await;
    for field in ["events", "changes"] {
        assert!(!details[field].as_array().unwrap().is_empty(), "{details}");
    }
    let submissions = [
        run(&format!("move run {transfer}")).await,
        run(&format!(
            "account transfer --account {recipient} --amount {TRANSFER_AMOUNT} {signer}"
        ))
        .await,
    ];
    for summary in submissions {
        assert_eq!(summary["success"], true, "{summary}");
        let reported_sender = summary["sender"].as_str().unwrap();
        assert_eq!(AccountAddress::from_str(reported_sender).unwrap(), sender);
    }
    let balance = info.client().view_apt_account_balance(recipient).await;
    assert_eq!(balance.unwrap().into_inner(), 2 * TRANSFER_AMOUNT);
}

/// Generates a key pair into `key_file`, then creates and funds its `SingleKey` account.
async fn create_account(
    info: &mut AptosPublicInfo,
    key_type: &str,
    key_file: &str,
    parse_public_key: fn(&str) -> AnyPublicKey,
) -> AccountAddress {
    run(&format!(
        "key generate --key-type {key_type} --output-file {key_file} --assume-yes"
    ))
    .await;
    let encoded_public_key = std::fs::read_to_string(format!("{key_file}.pub")).unwrap();
    let public_key = parse_public_key(&encoded_public_key);
    let address = AuthenticationKey::any_key(public_key.clone()).account_address();
    info.create_user_account_with_any_key(&public_key)
        .await
        .unwrap();
    info.mint(address, 10_000_000_000).await.unwrap();
    address
}

/// Runs `aptos <args>` and returns the `Result` of its JSON output.
async fn run(args: &str) -> Value {
    let tool = Tool::try_parse_from(["aptos"].into_iter().chain(args.split_whitespace())).unwrap();
    let output = tool
        .execute()
        .await
        .unwrap_or_else(|err| panic!("`aptos {args}` failed: {err}"));
    let mut output: Value = serde_json::from_str(&output).unwrap();
    output["Result"].take()
}
