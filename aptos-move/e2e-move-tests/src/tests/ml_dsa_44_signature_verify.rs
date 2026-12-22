// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! `ml_dsa_44::signature_verify` with `ML_DSA_44_NATIVES` on, just below and at gas feature
//! version `RELEASE_V1_51`, which adds the gas parameters of its native. Below that version both
//! parameters are zero, so the native refuses to run instead of verifying for free.

use crate::{assert_success, tests::common, MoveHarness};
use aptos_crypto::{ml_dsa_44, SigningKey, Uniform};
use aptos_framework::BuildOptions;
use aptos_gas_schedule::gas_feature_versions::RELEASE_V1_51;
use aptos_language_e2e_tests::account::Account;
use aptos_package_builder::PackageBuilder;
use aptos_types::{
    account_address::AccountAddress,
    on_chain_config::FeatureFlag,
    transaction::{AuxiliaryInfo, ExecutionStatus, TransactionStatus},
};
use move_core_types::{
    gas_algebra::{InternalGas, NumBytes},
    vm_status::AbortLocation,
};

/// Abort code of `ml_dsa_44::E_NATIVE_FUN_NOT_AVAILABLE` (3), in the `invalid_state` category.
const E_NATIVE_FUN_NOT_AVAILABLE: u64 = 0x3_0003;

const MESSAGE: &[u8] = b"ml_dsa_44 signature_verify gas probe";

const PROBE_SOURCE: &str = r#"
module 0xcafe::probe {
    use aptos_std::ml_dsa_44;

    public entry fun verify(signature: vector<u8>, public_key: vector<u8>, message: vector<u8>) {
        let signature = ml_dsa_44::new_signature_from_bytes(signature);
        let public_key = ml_dsa_44::new_public_key_from_bytes(public_key);
        assert!(ml_dsa_44::signature_verify(&signature, &public_key, message), 1);
    }
}
"#;

/// Publishes the probe module with `ML_DSA_44_NATIVES` on, then sets the gas schedule's feature
/// version to `gas_feature_version`.
fn setup(gas_feature_version: u64) -> (MoveHarness, Account) {
    let mut harness = MoveHarness::new_with_features(vec![FeatureFlag::ML_DSA_44_NATIVES], vec![]);
    let mut builder = PackageBuilder::new("Probe");
    builder.add_source("probe.move", PROBE_SOURCE);
    builder.add_local_dep(
        "AptosStdlib",
        &common::framework_dir_path("aptos-stdlib").to_string_lossy(),
    );
    builder.add_local_dep(
        "MoveStdlib",
        &common::framework_dir_path("move-stdlib").to_string_lossy(),
    );
    let dir = builder.write_to_temp().expect("package writes to temp dir");
    let account =
        harness.new_account_at(AccountAddress::from_hex_literal("0xcafe").expect("valid address"));
    assert_success!(harness.publish_package_with_options(
        &account,
        dir.path(),
        BuildOptions::move_2().set_latest_language()
    ));
    harness.modify_gas_schedule_raw(|schedule| schedule.feature_version = gas_feature_version);
    (harness, account)
}

/// Arguments of `0xcafe::probe::verify`: a valid signature on `MESSAGE`, and its public key.
fn verify_args() -> Vec<Vec<u8>> {
    let private_key = ml_dsa_44::PrivateKey::generate_for_testing();
    let public_key = ml_dsa_44::PublicKey::from(&private_key);
    let signature = private_key.sign_arbitrary_message(MESSAGE);
    [
        signature.to_bytes(),
        public_key.to_bytes(),
        MESSAGE.to_vec(),
    ]
    .iter()
    .map(|bytes| bcs::to_bytes(bytes).expect("vector<u8> serializes"))
    .collect()
}

#[test]
fn signature_verify_aborts_below_gas_feature_version_v1_51() {
    let (mut harness, account) = setup(RELEASE_V1_51 - 1);
    let params = harness.get_gas_params().1.natives.aptos_framework;
    assert!(params.ml_dsa_44_base.is_zero());
    assert!(params.ml_dsa_44_per_msg_byte_hashing.is_zero());

    let status = harness.run_entry_function(
        &account,
        str::parse("0xcafe::probe::verify").expect("valid function id"),
        vec![],
        verify_args(),
    );
    match status {
        TransactionStatus::Keep(ExecutionStatus::MoveAbort {
            location: AbortLocation::Module(module_id),
            code,
            ..
        }) => {
            assert_eq!(module_id.name().as_str(), "ml_dsa_44");
            assert_eq!(code, E_NATIVE_FUN_NOT_AVAILABLE);
        },
        status => panic!("expected an ml_dsa_44 abort, got {:?}", status),
    }
}

#[test]
fn signature_verify_charges_from_gas_feature_version_v1_51() {
    let (mut harness, account) = setup(RELEASE_V1_51);
    let params = harness.get_gas_params().1.natives.aptos_framework;
    let expected_cost = params.ml_dsa_44_base
        + params.ml_dsa_44_per_msg_byte_hashing * NumBytes::new(MESSAGE.len() as u64);
    assert!(!params.ml_dsa_44_base.is_zero());
    assert!(!params.ml_dsa_44_per_msg_byte_hashing.is_zero());

    let txn = harness.create_entry_function(
        &account,
        str::parse("0xcafe::probe::verify").expect("valid function id"),
        vec![],
        verify_args(),
    );
    let (status, gas_log, _, _) =
        harness.evaluate_gas_with_profiler_and_status_signed(txn, &AuxiliaryInfo::default());
    assert_success!(status);

    let native_costs: Vec<(usize, InternalGas)> = gas_log
        .exec_io
        .aggregate_gas_events()
        .ops
        .into_iter()
        .filter(|(op, _, _)| op.starts_with("0x1::ml_dsa_44::signature_verify_internal"))
        .map(|(_, hits, cost)| (hits, cost))
        .collect();
    assert_eq!(native_costs, vec![(1, expected_cost)]);
}
