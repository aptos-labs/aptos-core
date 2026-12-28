// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{
    auth_key, fund_ed25519_account, init_args, key_file_migrate_args, saved_field, saved_profile,
    sequence_number, transfer_args, Ed25519Account, TRANSFER_AMOUNT,
};
use crate::{
    aptos_cli::single_key_account::{generate_key, run, try_run},
    smoke_test_environment::SwarmBuilder,
};
use aptos_crypto::{ed25519::Ed25519PublicKey, ValidCryptoMaterialStringExt};
use aptos_forge::{AptosPublicInfo, Swarm};
use aptos_types::transaction::authenticator::AuthenticationKey;
use move_core_types::account_address::AccountAddress;
use tempfile::TempDir;

/// The fields that `aptos account pq-migrate` leaves as they are.
const LEGACY_FIELDS: [&str; 3] = ["private_key", "public_key", "account"];

/// The fields that sign for the account.
const KEY_FIELDS: [&str; 5] = [
    "private_key",
    "public_key",
    "account",
    "authentication",
    "signers",
];

// `--local` simulation blocks on tasks that it spawns, so it needs worker threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_migrate_ed25519_account_to_post_quantum() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let account = fund_ed25519_account(&mut info, &key_dir).await;
    orderless_migration_needs_account_resource(&info, &account).await;

    let profile = format!("migrate-{}", account.address.short_str_lossless());
    run(&init_args(&info, &account.key_file, &profile)).await;
    migrate_profile(&info, &account, &profile).await;

    // The Ed25519 key alone no longer signs for the account.
    let ed25519_signer = format!(
        "--private-key-file {} --sender-account {} --url {}",
        account.key_file,
        account.address,
        info.url()
    );
    let ed25519_transfer = transfer_args(&ed25519_signer);
    try_run(&ed25519_transfer)
        .await
        .expect_err(&ed25519_transfer);
    sign_on_every_path(&info, &format!("--profile {profile}")).await;

    already_migrated_account_is_left_as_it_is(&info, &account, &profile).await;
    init_imports_the_migrated_account(&info, &account, &profile).await;
    rotate_back_to_ed25519(&info, &account, &profile, &key_dir).await;
}

/// Has the CLI refuse to migrate `account`, which has no `Account` resource yet, in an
/// orderless transaction, which could not create the resource, without submitting it.
async fn orderless_migration_needs_account_resource(
    info: &AptosPublicInfo,
    account: &Ed25519Account,
) {
    let before = auth_key(info, account.address).await;
    let args = format!(
        "{} --replay-protection-type nonce",
        key_file_migrate_args(info, account)
    );
    let error = try_run(&args).await.expect_err(&args);
    assert!(error.contains("--replay-protection-type seqnum"), "{error}");
    assert_eq!(auth_key(info, account.address).await, before);
}

/// Migrates the account of `profile`, and checks that the profile keeps its legacy fields as
/// they were, and gets the account's `authentication` and the SLH-DSA-SHA2-128s signer added.
async fn migrate_profile(info: &AptosPublicInfo, account: &Ed25519Account, profile: &str) {
    let before = LEGACY_FIELDS.map(|field| saved_field(profile, field));

    let summary = run(&format!(
        "account pq-migrate --profile {profile} --assume-yes"
    ))
    .await;

    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    assert_eq!(
        auth_key(info, account.address).await,
        account.migrated_auth_key
    );
    for (field, before) in LEGACY_FIELDS.iter().zip(before) {
        assert_eq!(saved_field(profile, field), before, "{field}");
    }
    let saved = saved_profile(profile);
    let authentication = saved.authentication.expect("`authentication` is added");
    let migrated_auth_key = authentication.authentication_key().unwrap();
    assert_eq!(migrated_auth_key, account.migrated_auth_key);
    let indices: Vec<_> = saved.signers.iter().map(|s| s.public_key_index).collect();
    assert_eq!(indices, vec![1]);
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

/// Has the CLI migrate the migrated `account` again, with its key file and with `profile`,
/// which leaves the account and the profile as they are.
async fn already_migrated_account_is_left_as_it_is(
    info: &AptosPublicInfo,
    account: &Ed25519Account,
    profile: &str,
) {
    let address = account.address;
    let before = sequence_number(info, address).await;
    let profile_before = serde_yaml::to_value(saved_profile(profile)).unwrap();

    let summary = run(&key_file_migrate_args(info, account)).await;
    assert!(summary["transaction"].is_null(), "{summary}");
    let message = summary["message"].as_str().unwrap();
    assert!(message.contains("already migrated"), "{summary}");
    assert!(
        message.contains(&format!("--account {address}")),
        "{summary}"
    );

    let summary = run(&format!(
        "account pq-migrate --profile {profile} --assume-yes"
    ))
    .await;
    assert!(summary["transaction"].is_null(), "{summary}");
    let message = summary["message"].as_str().unwrap();
    assert!(
        message.contains("already signs with both keys"),
        "{summary}"
    );

    assert_eq!(sequence_number(info, address).await, before);
    assert_eq!(auth_key(info, address).await, account.migrated_auth_key);
    let profile_after = serde_yaml::to_value(saved_profile(profile)).unwrap();
    assert_eq!(profile_after, profile_before);
}

/// Has `aptos init` with the Ed25519 key save a profile for the migrated `account` with the
/// same keys as `profile`, then set that profile up again, which all its keys follow from the
/// Ed25519 key, and sign a transfer with it.
async fn init_imports_the_migrated_account(
    info: &AptosPublicInfo,
    account: &Ed25519Account,
    profile: &str,
) {
    let imported = format!("{profile}-import");

    for _ in 0..2 {
        run(&init_args(info, &account.key_file, &imported)).await;

        for field in KEY_FIELDS {
            assert_eq!(
                saved_field(&imported, field),
                saved_field(profile, field),
                "{field}"
            );
        }
    }
    let summary = run(&transfer_args(&format!("--profile {imported}"))).await;
    assert_eq!(summary["success"], true, "{summary}");
}

/// Rotates the migrated `account` of `profile` to a new Ed25519 key with `aptos account
/// rotate-key`, which the profile's two keys sign, and has the new key's profile sign a
/// transfer.
async fn rotate_back_to_ed25519(
    info: &AptosPublicInfo,
    account: &Ed25519Account,
    profile: &str,
    key_dir: &TempDir,
) {
    let new_key_file = key_dir.path().join("new-ed25519").display().to_string();
    let new_public_key = generate_key("ed25519", &new_key_file).await;
    let new_public_key = Ed25519PublicKey::from_encoded_string(new_public_key.trim()).unwrap();
    let rotated = format!("{profile}-rotated");

    let summary = run(&format!(
        "account rotate-key --profile {profile} --new-private-key-file {new_key_file} \
         --save-to-profile {rotated} --assume-yes"
    ))
    .await;

    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    let new_auth_key = AuthenticationKey::ed25519(&new_public_key);
    assert_eq!(auth_key(info, account.address).await, new_auth_key);
    let saved = saved_profile(&rotated);
    assert!(saved.authentication.is_none(), "{saved:?}");
    assert!(saved.signers.is_empty(), "{saved:?}");
    assert_eq!(saved.account, Some(account.address));
    let summary = run(&transfer_args(&format!("--profile {rotated}"))).await;
    assert_eq!(summary["success"], true, "{summary}");
    let stale_transfer = transfer_args(&format!("--profile {profile}"));
    try_run(&stale_transfer).await.expect_err(&stale_transfer);
}
