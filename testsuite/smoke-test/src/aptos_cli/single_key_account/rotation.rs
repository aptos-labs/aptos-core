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
async fn test_orderless_rotation_refused_without_account_resource() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    for key_type in &PQ_KEY_TYPES {
        orderless_rotation_needs_account_resource(&mut info, key_type).await;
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

/// A private key file, and the authentication key that the key gives an account.
struct AccountKey {
    file: String,
    auth_key: AuthenticationKey,
}

/// Rotates a new Ed25519 account with a proof to a second Ed25519 key, which adds that key to
/// the address lookup table. Then rotates it to a `key_type` key and back to the first Ed25519
/// key, and has the CLI sign a transfer with each of those two keys. Once the account leaves
/// the second key, the CLI must refuse to find the account by it.
async fn rotate_to_and_back(info: &mut AptosPublicInfo, key_type: &PqKeyType) {
    let to = format!("rotation to {}", key_type.name);
    let back = format!("rotation back from {}", key_type.name);
    let key_dir = TempDir::new().unwrap();
    let (file, address) = create_ed25519_account(info, &key_dir).await;
    let auth_key = AuthenticationKey::new(address.into_bytes());
    let ed25519_key = AccountKey { file, auth_key };
    let mapped_key = generate_ed25519_key(&key_dir, "mapped-ed25519").await;
    rotate(info, address, &ed25519_key, &mapped_key, "proven rotation").await;

    let new_key = generate_pq_key(&key_dir, key_type).await;
    assert_rotation_to_pq_key_alone_asks_first(info, address, &mapped_key, &new_key).await;
    rotate(info, address, &mapped_key, &new_key, &to).await;
    transfer(info, &new_key.file, address, &to).await;
    assert_key_lost_account(info, &mapped_key.file, address).await;

    rotate(info, address, &new_key, &ed25519_key, &back).await;
    transfer(info, &ed25519_key.file, address, &back).await;
}

/// Generates an Ed25519 key pair named `name` in `key_dir` with the CLI.
async fn generate_ed25519_key(key_dir: &TempDir, name: &str) -> AccountKey {
    let file = key_file(key_dir, name);
    let public_key = generate_key("ed25519", &file).await;
    let public_key = Ed25519PublicKey::from_encoded_string(&public_key).unwrap();
    let auth_key = AuthenticationKey::ed25519(&public_key);
    AccountKey { file, auth_key }
}

/// Generates a `key_type` key pair in `key_dir` with the CLI.
async fn generate_pq_key(key_dir: &TempDir, key_type: &PqKeyType) -> AccountKey {
    let file = key_file(key_dir, key_type.name);
    let public_key = (key_type.parse_public_key)(&generate_key(key_type.name, &file).await);
    let auth_key = AuthenticationKey::any_key(public_key);
    AccountKey { file, auth_key }
}

/// Rotates the account at `address` from key `from` to key `to`, and checks its new
/// authentication key. `rotation` names the rotation, for failure messages.
async fn rotate(
    info: &AptosPublicInfo,
    address: AccountAddress,
    from: &AccountKey,
    to: &AccountKey,
    rotation: &str,
) {
    let summary = run(&rotate_args(info, &from.file, address, &to.file)).await;
    let success = &summary["transaction"]["success"];
    assert_eq!(success, true, "{rotation}: {summary}");
    assert_eq!(account(info, address).await.0, to.auth_key, "{rotation}");
}

/// Asserts that a rotation to the post-quantum key `to`, which would then control the account
/// alone, asks for confirmation: answered with no, it leaves the account as it is.
async fn assert_rotation_to_pq_key_alone_asks_first(
    info: &AptosPublicInfo,
    address: AccountAddress,
    from: &AccountKey,
    to: &AccountKey,
) {
    let before = account(info, address).await;
    let args =
        rotate_args(info, &from.file, address, &to.file).replace("--assume-yes", "--assume-no");
    let error = try_run(&args).await.expect_err(&args);
    assert!(error.contains("Aborted command"), "`aptos {args}`: {error}");
    assert_eq!(account(info, address).await, before, "`aptos {args}`");
}

/// Asserts that `aptos account lookup-address` and `aptos init` refuse the Ed25519 key in
/// `key_file`, which the address lookup table still maps to the account at `address` after
/// the account rotated away from it. `aptos init` also refuses it with `--account`.
async fn assert_key_lost_account(info: &AptosPublicInfo, key_file: &str, address: AccountAddress) {
    let url = info.url();
    let lookup = format!("account lookup-address --public-key-file {key_file}.pub --url {url}");
    let init = format!(
        "init --network custom --rest-url {url} --skip-faucet --private-key-file {key_file} \
         --profile lost-key --assume-yes"
    );
    let expected = format!("no longer controls account {address}");
    for args in [lookup, init.clone()] {
        let error = try_run(&args).await.expect_err(&args);
        assert!(error.contains(&expected), "`aptos {args}`: {error}");
    }

    let init_with_account = format!("{init} --account {address}");
    let error = try_run(&init_with_account)
        .await
        .expect_err(&init_with_account);
    let expected = format!("does not control account {address}");
    assert!(
        error.contains(&expected),
        "`aptos {init_with_account}`: {error}"
    );
}

/// Funds a new Ed25519 key's address without creating its `Account` resource, as for a
/// stateless account (AIP-115). Has the CLI refuse to rotate it to a `key_type` key in an
/// orderless transaction, which could not create the resource, without submitting it. Then
/// rotates it with a sequence number, whose transaction creates the resource.
async fn orderless_rotation_needs_account_resource(
    info: &mut AptosPublicInfo,
    key_type: &PqKeyType,
) {
    let name = key_type.name;
    let key_dir = TempDir::new().unwrap();
    let ed25519_key = generate_ed25519_key(&key_dir, "ed25519").await;
    let address = ed25519_key.auth_key.account_address();
    info.mint(address, 10_000_000_000).await.unwrap();
    assert!(!has_account_resource(info, address).await, "{name}");

    let new_key = generate_pq_key(&key_dir, key_type).await;
    let args = format!(
        "{} --replay-protection-type nonce",
        rotate_args(info, &ed25519_key.file, address, &new_key.file)
    );
    let error = try_run(&args).await.expect_err(name);
    assert!(
        error.contains("--replay-protection-type seqnum"),
        "{name}: {error}"
    );
    assert!(!has_account_resource(info, address).await, "{name}");

    let rotation = format!("rotation to {name} with a sequence number");
    rotate(info, address, &ed25519_key, &new_key, &rotation).await;
}

/// Whether the account at `address` has an `Account` resource.
async fn has_account_resource(info: &AptosPublicInfo, address: AccountAddress) -> bool {
    info.client()
        .get_account_resource(address, "0x1::account::Account")
        .await
        .is_ok()
}

/// Has the CLI refuse to rotate a new Ed25519 account to a `key_type` key while its
/// flag is off, without submitting a transaction, and refuse `aptos init` with that key.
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

    let init = format!(
        "init --network custom --rest-url {} --skip-faucet --private-key-file {new_key} \
         --profile disabled --assume-yes",
        info.url()
    );
    let error = try_run(&init).await.expect_err(&init);
    assert!(
        error.contains(&format!("{flag:?}")),
        "`aptos {init}`: {error}"
    );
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
