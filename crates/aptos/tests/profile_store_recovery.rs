// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Regression through public commands. No network, funded accounts, or real keys.
#![cfg(unix)]

use std::{fs, path::Path, process::Command};

fn cli(root: &Path, args: &[&str], ok: bool) -> String {
    let home = root.join("home");
    let out = Command::new(env!("CARGO_BIN_EXE_aptos"))
        .args(args)
        .current_dir(root)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("APTOS_DISABLE_TELEMETRY", "true")
        .env("APTOS_DISABLE_CLI_TELEMETRY", "true")
        .env("APTOS_DISABLE_UPDATE_CHECK", "1")
        .env_remove("APTOS_FORCE_ENABLE_TELEMETRY")
        .output()
        .unwrap();
    let msg = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), ok, "{args:?}: {msg}");
    msg
}

#[test]
fn public_commands_read_repair_and_retire_only_the_tracked_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("home")).unwrap();
    let aptos = root.join(".aptos");
    fs::create_dir(&aptos).unwrap();
    let legacy = aptos.join("config.yml");
    let v2 = aptos.join("profiles-v2.yaml");
    let old="profiles:\n  good: { account: 0x10, public_key: null }\n  spare: { account: '0x11', public_key: null }\n";
    let extra = format!("extra_metadata: retained\n{old}");
    fs::write(&legacy, &extra).unwrap();
    assert!(cli(
        root,
        &["config", "show-profiles", "--profile", "good"],
        true
    )
    .contains("good"));
    let missing = cli(
        root,
        &["config", "show-profiles", "--profile", "absent"],
        true,
    );
    assert!(missing.contains("\"Result\": {}"));
    cli(root, &["config", "upgrade-profiles"], false);
    assert_eq!(fs::read(&legacy).unwrap(), extra.as_bytes());

    fs::write(&legacy, old).unwrap();
    assert!(cli(root, &["config", "upgrade-profiles"], true).contains("private keys"));
    let mut active = fs::read_to_string(&v2).unwrap();
    let index = active.find("profiles:").unwrap() + "profiles:".len();
    active.insert_str(
        index,
        "\n  typo: {authentication: {type: not_a_real_signer}}\n  bad_binding: {signers: [{public_key_index: 0, source: {type: external_signer, reference: example}}]}",
    );
    fs::write(&v2, active).unwrap();
    let summary = cli(root, &["config", "show-profiles"], true);
    assert!(summary.contains("\"good\": {"));
    assert!(summary.contains("profile \"typo\" could not be decoded"));
    assert!(summary.contains("profile \"bad_binding\" is invalid"));
    assert!(!summary.contains("\"typo\": {"));
    assert!(!summary.contains("\"bad_binding\": {"));
    cli(
        root,
        &["config", "show-profiles", "--profile", "good"],
        true,
    );
    assert!(cli(
        root,
        &["config", "show-profiles", "--profile", "typo"],
        false
    )
    .contains("typo"));
    assert!(cli(
        root,
        &[
            "config",
            "delete-profile",
            "--profile",
            "typo",
            "--profile",
            "bad_binding"
        ],
        true
    )
    .contains("profiles-v2.yaml only"));
    assert_eq!(fs::read(&legacy).unwrap(), old.as_bytes());
    cli(
        root,
        &["config", "cleanup-legacy-snapshot", "--assume-no"],
        false,
    );
    assert!(legacy.is_file());

    fs::write(&legacy, format!("{old}# changed by an old CLI\n")).unwrap();
    cli(
        root,
        &["config", "cleanup-legacy-snapshot", "--assume-yes"],
        false,
    );
    assert!(legacy.is_file());
    fs::write(&legacy, old).unwrap();
    let held = aptos.join(".legacy-snapshot-cleanup");
    fs::rename(&legacy, &held).unwrap();
    let message = cli(
        root,
        &["config", "delete-profile", "--profile", "spare"],
        true,
    );
    assert!(message.contains("plaintext private key"));
    assert!(message.contains("resume interrupted cleanup"));
    assert_eq!(fs::read(&held).unwrap(), old.as_bytes());
    cli(
        root,
        &["config", "cleanup-legacy-snapshot", "--assume-yes"],
        true,
    );
    assert!(!held.exists());
    assert!(!legacy.exists());
    cli(
        root,
        &["config", "show-profiles", "--profile", "good"],
        true,
    );
}
