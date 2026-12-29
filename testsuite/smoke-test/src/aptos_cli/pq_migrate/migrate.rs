// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{fund_ed25519_account, init_args, saved_field, transfer_args, TRANSFER_AMOUNT};
use crate::{
    aptos_cli::single_key_account::{generate_key, run},
    smoke_test_environment::SwarmBuilder,
};
use aptos_forge::Swarm;
use move_core_types::account_address::AccountAddress;
use tempfile::TempDir;

/// The fields that `aptos account pq-migrate` leaves as they are.
const LEGACY_FIELDS: [&str; 3] = ["private_key", "public_key", "account"];

/// The `authentication` of a profile for a post-quantum account.
const HYBRID_AUTHENTICATION: &str = "{type: hybrid, derivation_scheme: ed25519-hkdf-sha512-v1}";

// `--local` simulation blocks on tasks that it spawns, so it needs worker threads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_migrate_ed25519_account_to_post_quantum() {
    let swarm = SwarmBuilder::new_local(1).with_aptos().build().await;
    let mut info = swarm.aptos_public_info();
    let key_dir = TempDir::new().unwrap();
    let account = fund_ed25519_account(&mut info, &key_dir).await;
    let profile = format!("migrate-{}", account.address.short_str_lossless());
    run(&init_args(&info, &account.key_file, &profile)).await;

    migrate_profile(&profile).await;
    sign_on_every_path(&format!("--profile {profile}")).await;

    // `aptos init` with the Ed25519 key alone sets up a profile that signs with both keys.
    let imported = format!("{profile}-import");
    run(&init_args(&info, &account.key_file, &imported)).await;
    assert_hybrid_authentication(&imported);
    let summary = run(&transfer_args(&format!("--profile {imported}"))).await;
    assert_eq!(summary["success"], true, "{summary}");

    rotate_back_to_ed25519(&profile, &key_dir).await;
}

/// Migrates the account of `profile`, and checks that the profile keeps its legacy fields as
/// they were and gets the `authentication` of a post-quantum account.
async fn migrate_profile(profile: &str) {
    let before = LEGACY_FIELDS.map(|field| saved_field(profile, field));

    let summary = run(&format!(
        "account pq-migrate --profile {profile} --assume-yes"
    ))
    .await;

    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    for (field, before) in LEGACY_FIELDS.iter().zip(before) {
        assert_eq!(saved_field(profile, field), before, "{field}");
    }
    assert_hybrid_authentication(profile);
}

/// Asserts that profile `profile` has the `authentication` of a post-quantum account.
fn assert_hybrid_authentication(profile: &str) {
    let expected: serde_yaml::Value = serde_yaml::from_str(HYBRID_AUTHENTICATION).unwrap();
    assert_eq!(
        saved_field(profile, "authentication"),
        expected,
        "{profile}"
    );
}

/// Has the CLI sign a transfer with `signer` on each simulation path and on submission.
async fn sign_on_every_path(signer: &str) {
    let transfer = format!(
        "--function-id 0x1::aptos_account::transfer --args address:{} u64:{TRANSFER_AMOUNT} \
         {signer} --assume-yes",
        AccountAddress::random()
    );
    for simulation in ["move simulate", "move simulate --local", "move run --local"] {
        let summary = run(&format!("{simulation} {transfer}")).await;
        assert_eq!(summary["success"], true, "{simulation}: {summary}");
    }
    let summary = run(&transfer_args(signer)).await;
    assert_eq!(summary["success"], true, "{summary}");
}

/// Rotates the migrated account of `profile`, which both its keys sign for, to a new Ed25519
/// key with `aptos account rotate-key`, and has the new key's profile sign a transfer.
async fn rotate_back_to_ed25519(profile: &str, key_dir: &TempDir) {
    let new_key_file = key_dir.path().join("new-ed25519").display().to_string();
    generate_key("ed25519", &new_key_file).await;
    let rotated = format!("{profile}-rotated");

    let summary = run(&format!(
        "account rotate-key --profile {profile} --new-private-key-file {new_key_file} \
         --save-to-profile {rotated} --assume-yes"
    ))
    .await;

    assert_eq!(summary["transaction"]["success"], true, "{summary}");
    let summary = run(&transfer_args(&format!("--profile {rotated}"))).await;
    assert_eq!(summary["success"], true, "{summary}");
}
