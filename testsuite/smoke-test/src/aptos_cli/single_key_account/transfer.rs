// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{generate_key, run, PqKeyType, PQ_KEY_TYPES};
use crate::smoke_test_environment::SwarmBuilder;
use aptos_forge::{AptosPublicInfo, Swarm};
use aptos_types::transaction::authenticator::AuthenticationKey;
use move_core_types::account_address::AccountAddress;
use std::str::FromStr;
use tempfile::TempDir;

const TRANSFER_AMOUNT: u64 = 100;

// `--local` simulation blocks on tasks that it spawns, so it needs worker threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_pq_key_account_transfer() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    for key_type in &PQ_KEY_TYPES {
        let key_file = key_dir.path().join(key_type.name).display().to_string();
        single_key_account_transfer(&mut info, key_type, &key_file).await;
    }
}

/// Generates a `key_type` key into `key_file` with the CLI and has the CLI sign
/// transfers from its account with the key file, on every simulation and
/// submission path.
async fn single_key_account_transfer(
    info: &mut AptosPublicInfo,
    key_type: &PqKeyType,
    key_file: &str,
) {
    let name = key_type.name;
    let sender = create_account(info, key_type, key_file).await;

    let recipient = AccountAddress::random();
    let signer = format!(
        "--private-key-file {key_file} --url {} --assume-yes",
        info.url()
    );
    let transfer = format!(
        "--function-id 0x1::aptos_account::transfer --args address:{recipient} u64:{TRANSFER_AMOUNT} {signer}"
    );
    simulate(name, &transfer).await;
    let submissions = [
        run(&format!("move run {transfer}")).await,
        run(&format!(
            "account transfer --account {recipient} --amount {TRANSFER_AMOUNT} {signer}"
        ))
        .await,
    ];
    for summary in submissions {
        assert_eq!(summary["success"], true, "{name}: {summary}");
        let reported_sender = summary["sender"].as_str().unwrap();
        assert_eq!(
            AccountAddress::from_str(reported_sender).unwrap(),
            sender,
            "{name}"
        );
    }
    let balance = info.client().view_apt_account_balance(recipient).await;
    assert_eq!(balance.unwrap().into_inner(), 2 * TRANSFER_AMOUNT, "{name}");
}

/// Has the CLI simulate the transfer of `transfer_args`, signed by a `key_type` key, on
/// every simulation path.
async fn simulate(key_type: &str, transfer_args: &str) {
    for simulation in ["move simulate", "move simulate --local", "move run --local"] {
        let summary = run(&format!("{simulation} {transfer_args}")).await;
        assert_eq!(
            summary["success"], true,
            "{key_type} {simulation}: {summary}"
        );
    }
    let details = run(&format!("move simulate --show-details {transfer_args}")).await;
    for field in ["events", "changes"] {
        assert!(
            !details[field].as_array().unwrap().is_empty(),
            "{key_type}: {details}"
        );
    }
}

/// Generates a key pair into `key_file`, then creates and funds its `SingleKey` account.
async fn create_account(
    info: &mut AptosPublicInfo,
    key_type: &PqKeyType,
    key_file: &str,
) -> AccountAddress {
    let public_key = (key_type.parse_public_key)(&generate_key(key_type.name, key_file).await);
    let address = AuthenticationKey::any_key(public_key.clone()).account_address();
    info.create_user_account_with_any_key(&public_key)
        .await
        .unwrap();
    info.mint(address, 10_000_000_000).await.unwrap();
    address
}
