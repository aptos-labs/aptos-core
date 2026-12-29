// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Regression through the real CLI binary, without a node or wallet.
//! Uses only the public test-vector profiles from aptos-cli-common.

// Windows home-directory resolution uses a known OS folder rather than HOME.
// Run child CLIs only where the test can isolate their profile store.
#![cfg(unix)]

use aptos_cli_common::CliConfig;
use aptos_types::{
    account_address::AccountAddress,
    chain_id::ChainId,
    transaction::{
        authenticator::{AccountAuthenticator, TransactionAuthenticator},
        RawTransaction, Script, SignedTransaction,
    },
};
use serde_json::Value as Json;
use serde_yaml::Value as Yaml;
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        fs::create_dir(root.join(".aptos")).unwrap();
        Self {
            _temp: temp,
            root,
            home,
        }
    }

    fn cli(&self, args: &[&str], success: bool) -> Output {
        let output = Command::new(env!("CARGO_BIN_EXE_aptos"))
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .env("APTOS_DISABLE_TELEMETRY", "true")
            .env("APTOS_DISABLE_CLI_TELEMETRY", "true")
            .env("APTOS_DISABLE_UPDATE_CHECK", "1")
            .env("RAYON_NUM_THREADS", "2")
            .env("TOKIO_WORKER_THREADS", "2")
            .env_remove("APTOS_FORCE_ENABLE_TELEMETRY")
            .output()
            .unwrap();
        assert_eq!(
            output.status.success(),
            success,
            "aptos {args:?}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn result(&self, args: &[&str]) -> Json {
        let output = self.cli(args, true);
        let json: Json = serde_json::from_slice(&output.stdout).unwrap();
        json.get("Result").expect("CLI result envelope").clone()
    }

    fn named_address(&self, profile: &str) -> AccountAddress {
        let args = format!("compat_addr={profile}");
        let modules = self.result(&[
            "move",
            "compile",
            "--package-dir",
            "pkg",
            "--named-addresses",
            &args,
            "--skip-fetch-latest-git-deps",
        ]);
        let module = modules[0].as_str().unwrap();
        let (address, name) = module.split_once("::").unwrap();
        assert_eq!(name, "Compatibility");
        AccountAddress::from_hex_literal(&format!("0x{}", address.trim_start_matches("0x")))
            .unwrap()
    }

    fn raw(&self, sender: AccountAddress) -> Vec<u8> {
        // Expired, empty script; it cannot be used for a real transfer.
        let raw = RawTransaction::new_script(
            sender,
            0,
            Script::new(vec![], vec![], vec![]),
            1_000,
            100,
            1,
            ChainId::new(2),
        );
        let bytes = bcs::to_bytes(&raw).unwrap();
        fs::write(self.root.join("raw.bcs"), &bytes).unwrap();
        bytes
    }

    fn sign(&self, profile: &str, expected_chain: &str, output: &str, success: bool) {
        let approved =
            aptos_crypto::HashValue::sha3_256_of(&fs::read(self.root.join("raw.bcs")).unwrap())
                .to_hex();
        self.cli(
            &[
                "account",
                "sign-transaction",
                "--profile",
                profile,
                "--raw-transaction",
                "raw.bcs",
                "--expected-chain-id",
                expected_chain,
                "--output",
                output,
                "--approve-raw-hash",
                &approved,
            ],
            success,
        );
    }
}

#[test]
fn legacy_and_explicit_profiles_work_through_real_cli() {
    let fixture = Fixture::new();
    let mut examples: CliConfig = serde_yaml::from_str(include_str!(
        "../../aptos-cli-common/src/account_key/tests/profile_examples.yaml"
    ))
    .unwrap();
    let rotated = AccountAddress::from_hex_literal("0x1234").unwrap();
    let mut legacy = examples.remove_profile("legacy_ed25519").unwrap();
    legacy.account = Some(rotated);
    // No live RPC/faucet endpoints in this fixture.
    legacy.rest_url = Some("http://127.0.0.1:1/v1".into());
    legacy.faucet_url = Some("http://127.0.0.1:1".into());
    let mut config = CliConfig::default();
    config
        .profiles
        .as_mut()
        .unwrap()
        .insert("compat_rotated".into(), legacy);
    let legacy_file = fixture.root.join(".aptos/config.yaml");
    let legacy_bytes = serde_yaml::to_string(&config).unwrap().into_bytes();
    fs::write(&legacy_file, &legacy_bytes).unwrap();

    fs::create_dir_all(fixture.root.join("pkg/sources")).unwrap();
    fs::write(
        fixture.root.join("pkg/Move.toml"),
        "[package]\nname = \"ProfileCompatibility\"\nversion = \"0.0.1\"\n[addresses]\ncompat_addr = \"_\"\n",
    ).unwrap();
    fs::write(
        fixture.root.join("pkg/sources/compat.move"),
        "module compat_addr::Compatibility { public fun value(): u64 { 7 } }",
    )
    .unwrap();
    let before = fixture.result(&["config", "show-profiles"]);
    assert_eq!(fixture.named_address("compat_rotated"), rotated);

    fixture.cli(&["config", "upgrade-profiles"], true);
    assert_eq!(fs::read(&legacy_file).unwrap(), legacy_bytes);
    assert_eq!(fixture.result(&["config", "show-profiles"]), before);
    assert_eq!(fixture.named_address("compat_rotated"), rotated);

    let v2_file = fixture.root.join(".aptos/profiles-v2.yaml");
    let mut v2: Yaml = serde_yaml::from_slice(&fs::read(&v2_file).unwrap()).unwrap();
    assert_eq!(v2["schema_version"].as_u64(), Some(2));
    // Preserve the real v2 envelope; only replace fixtures under profiles.
    for name in [
        "ed25519",
        "single_key",
        "multi_ed25519",
        "multi_key",
        "multi_ed_partial",
        "keyless_watch_only",
    ] {
        let mut profile = examples.remove_profile(name).unwrap();
        profile.rest_url = Some("http://127.0.0.1:1/v1".into());
        let profile_name = format!("compat_{name}");
        v2["profiles"].as_mapping_mut().unwrap().insert(
            Yaml::String(profile_name),
            serde_yaml::to_value(profile).unwrap(),
        );
    }
    fs::write(&v2_file, serde_yaml::to_string(&v2).unwrap()).unwrap();
    let stored = v2["profiles"].as_mapping().unwrap();
    let account = |name: &str| {
        let profile = stored.get(&Yaml::String(name.into())).unwrap();
        AccountAddress::from_hex_literal(&format!(
            "0x{}",
            profile["account"]
                .as_str()
                .unwrap()
                .trim_start_matches("0x")
        ))
        .unwrap()
    };
    assert_eq!(
        fixture.named_address("compat_multi_key"),
        account("compat_multi_key")
    );
    assert_eq!(
        fixture.named_address("compat_keyless_watch_only"),
        account("compat_keyless_watch_only")
    );

    // Commands with preflight reads must reject the profile/sender conflict before
    // contacting even an unavailable REST endpoint or returning an empty success.
    for mut args in [
        vec!["stake", "add-stake", "--amount", "1"],
        vec![
            "stake",
            "create-staking-contract",
            "--operator",
            "0x1",
            "--voter",
            "0x1",
            "--amount",
            "1",
            "--commission-percentage",
            "0",
        ],
        vec![
            "governance",
            "vote",
            "--pool-addresses",
            "0x1",
            "--proposal-id",
            "0",
            "--yes",
        ],
        vec![
            "governance",
            "delegation-pool",
            "vote",
            "--delegation-pool-address",
            "0x1",
            "--proposal-id",
            "0",
            "--yes",
        ],
        vec![
            "move",
            "create-resource-account-and-publish-package",
            "--address-name",
            "compat_addr",
            "--seed",
            "compat",
            "--package-dir",
            "pkg",
        ],
    ] {
        args.extend([
            "--profile",
            "compat_multi_key",
            "--sender-account",
            "0x1234",
            "--url",
            "http://127.0.0.1:1/v1",
            "--assume-yes",
        ]);
        let output = fixture.cli(&args, false);
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("sender does not match the explicit profile account"),
            "unexpected error: {:?}",
            output
        );
    }

    // Compare the actual protocol envelope, not the YAML label.
    for (profile, expected) in [
        ("compat_rotated", [0, 0]),
        ("compat_ed25519", [0, 0]),
        ("compat_multi_ed25519", [1, 0]),
        ("compat_single_key", [4, 2]),
        ("compat_multi_key", [4, 3]),
    ] {
        let raw = fixture.raw(account(profile));
        let filename = format!("{profile}.bcs");
        fixture.sign(profile, "2", &filename, true);
        let output = fixture.root.join(&filename);
        let bytes = fs::read(&output).unwrap();
        let signed: SignedTransaction = bcs::from_bytes(&bytes).unwrap();
        assert_eq!(bcs::to_bytes(signed.raw_transaction_ref()).unwrap(), raw);
        signed.verify_signature().unwrap();
        let envelope = match signed.authenticator_ref() {
            TransactionAuthenticator::Ed25519 { .. } => [0, 0],
            TransactionAuthenticator::MultiEd25519 { .. } => [1, 0],
            TransactionAuthenticator::SingleSender {
                sender: AccountAuthenticator::SingleKey { .. },
            } => [4, 2],
            TransactionAuthenticator::SingleSender {
                sender: AccountAuthenticator::MultiKey { authenticator },
            } => {
                assert_eq!(
                    authenticator
                        .signatures()
                        .iter()
                        .map(|(index, _)| *index)
                        .collect::<Vec<_>>(),
                    vec![0, 1]
                );
                [4, 3]
            },
            other => panic!("unexpected authenticator: {other:?}"),
        };
        assert_eq!(envelope, expected, "{profile}");
        fixture.sign(profile, "2", &filename, false);
        assert_eq!(
            fs::read(output).unwrap(),
            bytes,
            "output must not be overwritten"
        );
    }

    for (profile, sender, chain) in [
        ("compat_ed25519", rotated, "2"),
        ("compat_ed25519", account("compat_ed25519"), "1"),
        (
            "compat_multi_ed_partial",
            account("compat_multi_ed_partial"),
            "2",
        ),
        (
            "compat_keyless_watch_only",
            account("compat_keyless_watch_only"),
            "2",
        ),
    ] {
        fixture.raw(sender);
        fixture.sign(profile, chain, "refused.bcs", false);
        assert!(!fixture.root.join("refused.bcs").exists());
    }
    assert_eq!(fs::read(legacy_file).unwrap(), legacy_bytes);
}

#[test]
fn offline_preview_and_approval_are_bound_to_the_reviewed_input() {
    use aptos_types::transaction::{
        EntryFunction, Multisig, TransactionExecutable, TransactionExtraConfig, TransactionPayload,
        TransactionPayloadInner,
    };
    use move_core_types::{identifier::Identifier, language_storage::ModuleId};

    let fixture = Fixture::new(); // no config exists: inspect/reject must not need any key
    let base = [
        "account",
        "sign-transaction",
        "--raw-transaction",
        "raw.bcs",
        "--expected-chain-id",
        "2",
    ];
    let inspect = [base.as_slice(), &["--inspect-only"]].concat();
    let entry = EntryFunction::new(
        ModuleId::new(AccountAddress::ONE, Identifier::new("example").unwrap()),
        Identifier::new("set").unwrap(),
        vec![],
        vec![vec![0xAB, 0xCD]],
    );
    let txn = |payload| {
        RawTransaction::new(
            AccountAddress::ONE,
            7,
            payload,
            2000,
            10,
            12345,
            ChainId::new(2),
        )
    };
    let write = |raw: &RawTransaction| {
        fs::write(fixture.root.join("raw.bcs"), bcs::to_bytes(raw).unwrap()).unwrap()
    };
    let normal = txn(TransactionPayload::EntryFunction(entry.clone()));
    write(&normal);
    let preview = fixture.result(&inspect);
    assert_eq!(preview["chain_id"], 2);
    assert_eq!(preview["replay_protector"]["SequenceNumber"], 7);
    assert_eq!(preview["max_gas_amount"], 2000);
    assert_eq!(preview["gas_unit_price_octas"], 10);
    assert_eq!(preview["max_gas_fee_octas"], "20000");
    assert_eq!(preview["expiration_timestamp_secs"], 12345);
    assert!(preview["payload"]["function"]
        .as_str()
        .unwrap()
        .ends_with("::example::set"));
    assert_eq!(preview["payload"]["arguments_bcs_hex"][0], "abcd");
    let approved = preview["raw_bcs_sha3_256"].as_str().unwrap();
    assert_eq!(
        approved,
        aptos_crypto::HashValue::sha3_256_of(&bcs::to_bytes(&normal).unwrap()).to_hex()
    );
    let sign = [base.as_slice(), &["--output", "signed.bcs"]].concat();
    let declined = fixture.cli(&sign, false);
    assert!(String::from_utf8_lossy(&declined.stdout).contains("--approve-raw-hash"));
    assert!(!fixture.root.join("signed.bcs").exists());

    let multisig = AccountAddress::from_hex_literal("0x123").unwrap();
    write(&txn(TransactionPayload::Payload(
        TransactionPayloadInner::V1 {
            executable: TransactionExecutable::EntryFunction(entry),
            extra_config: TransactionExtraConfig::V1 {
                multisig_address: Some(multisig),
                replay_protection_nonce: Some(42),
            },
        },
    )));
    let updated = fixture.result(&inspect);
    assert_ne!(updated["raw_bcs_sha3_256"], approved);
    assert_eq!(updated["replay_protector"]["Nonce"], 42);
    assert_eq!(updated["multisig_account"], multisig.to_standard_string());
    let rejected = fixture.cli(
        &[sign.as_slice(), &["--approve-raw-hash", approved]].concat(),
        false,
    );
    assert!(String::from_utf8_lossy(&rejected.stdout).contains("digest differs"));
    assert!(!fixture.root.join("signed.bcs").exists());

    for (payload, reason) in [
        (
            TransactionPayload::Multisig(Multisig {
                multisig_address: multisig,
                transaction_payload: None,
            }),
            "Stored multisig proposal",
        ),
        (
            TransactionPayload::Payload(TransactionPayloadInner::V1 {
                executable: TransactionExecutable::Encrypted,
                extra_config: TransactionExtraConfig::V1 {
                    multisig_address: None,
                    replay_protection_nonce: Some(11),
                },
            }),
            "Encrypted executable",
        ),
    ] {
        write(&txn(payload));
        let opaque = fixture.result(&inspect);
        assert_eq!(opaque["payload"]["kind"], "opaque");
        assert!(opaque["payload"]["reason"]
            .as_str()
            .unwrap()
            .contains(reason));
        if reason.starts_with("Stored") {
            assert_eq!(opaque["multisig_account"], multisig.to_standard_string());
        } else {
            assert_eq!(opaque["replay_protector"]["Nonce"], 11);
        }
        let rejected = fixture.cli(
            &[sign.as_slice(), &[
                "--approve-raw-hash",
                opaque["raw_bcs_sha3_256"].as_str().unwrap(),
            ]]
            .concat(),
            false,
        );
        assert!(String::from_utf8_lossy(&rejected.stdout).contains("Refusing offline signature"));
        assert!(!fixture.root.join("signed.bcs").exists());
    }
}

#[test]
fn session_summary_reports_nonce_instead_of_sequence_number() {
    use std::time::{SystemTime, UNIX_EPOCH};

    let fixture = Fixture::new();
    let mut examples: CliConfig = serde_yaml::from_str(include_str!(
        "../../aptos-cli-common/src/account_key/tests/profile_examples.yaml"
    ))
    .unwrap();
    let mut legacy = examples.remove_profile("legacy_ed25519").unwrap();
    let sender = legacy.public_key.as_ref().unwrap().account_address();
    let sender = sender.to_hex_literal();
    legacy.account = Some(AccountAddress::from_hex_literal(&sender).unwrap());
    let mut config = CliConfig::default();
    config
        .profiles
        .as_mut()
        .unwrap()
        .insert("default".into(), legacy);
    fs::write(
        fixture.root.join(".aptos/config.yaml"),
        serde_yaml::to_string(&config).unwrap(),
    )
    .unwrap();

    fixture.cli(&["move", "sim", "init", "--path", "s"], true);
    fixture.cli(
        &[
            "move",
            "sim",
            "fund",
            "--session",
            "s",
            "--account",
            &sender,
            "--amount",
            "10000000000",
        ],
        true,
    );
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_micros()
        .to_string();
    fixture.cli(
        &[
            "move",
            "sim",
            "new-block",
            "--session",
            "s",
            "--timestamp-usecs",
            &timestamp,
        ],
        true,
    );

    for mode in ["nonce", "seqnum"] {
        let result = fixture.result(&[
            "move",
            "run",
            "--function-id",
            "0x1::aptos_account::transfer",
            "--args",
            "address:0x7777",
            "u64:1",
            "--session",
            "s",
            "--profile",
            "default",
            "--gas-unit-price",
            "100",
            "--max-gas",
            "2000000",
            "--replay-protection-type",
            mode,
            "--assume-yes",
        ]);
        assert_eq!(result["success"].as_bool(), Some(true));
        if mode == "nonce" {
            assert!(result.get("sequence_number").is_none());
            assert!(result["replay_protector"]["Nonce"].as_u64().is_some());
        } else {
            assert_eq!(result["sequence_number"].as_u64(), Some(0));
            assert_eq!(
                result["replay_protector"]["SequenceNumber"].as_u64(),
                Some(0)
            );
        }
    }
}
