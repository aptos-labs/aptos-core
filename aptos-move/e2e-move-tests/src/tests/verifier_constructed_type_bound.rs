// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Tests for `TimedFeatureFlag::BoundVerifierConstructedTypes`: the bytecode verifier rejects
//! code that constructs a type deeper than 20 or larger than 128 nodes.

use crate::{assert_success, assert_vm_status, tests::common, MoveHarness};
use aptos_framework::BuildOptions;
use aptos_package_builder::PackageBuilder;
use aptos_transaction_simulation::Account;
use aptos_types::{on_chain_config::TimedFeatureFlag, transaction::TransactionStatus};
use move_core_types::{account_address::AccountAddress, vm_status::StatusCode};

const ADDR: &str = "0xc0de";

fn nested_vector(depth: usize, inner: &str) -> String {
    format!("{}{}{}", "vector<".repeat(depth), inner, ">".repeat(depth))
}

/// Source of a module whose `construct` function calls `nest` with `type_arg`, constructing
/// `vector^18<type_arg>`.
fn module_source(type_arg: &str) -> String {
    let nest_return = nested_vector(18, "T");
    format!(
        r#"
        module 0xc0de::m {{
            public fun nest<T: drop>(): {nest_return} {{ vector[] }}

            public fun construct() {{ nest<{type_arg}>(); }}

            public entry fun unrelated() {{}}
        }}
        "#
    )
}

/// Depth 20: at the bound.
fn at_bound_source() -> String {
    module_source("vector<u8>")
}

/// Depth 21: one above the bound.
fn over_bound_source() -> String {
    module_source("vector<vector<u8>>")
}

/// The bound is off at genesis. Enabling it moves the block time to its activation and triggers a
/// reconfiguration.
fn harness_with_bound(enabled: bool) -> (MoveHarness, Account) {
    let mut h = MoveHarness::new();
    if enabled {
        enable_bound(&mut h);
    }
    let account = h.new_account_at(AccountAddress::from_hex_literal(ADDR).expect("valid address"));
    (h, account)
}

fn enable_bound(h: &mut MoveHarness) {
    h.set_timed_feature(TimedFeatureFlag::BoundVerifierConstructedTypes, true);
}

fn publish(h: &mut MoveHarness, account: &Account, source: &str) -> TransactionStatus {
    let mut builder = PackageBuilder::new("Package");
    builder.add_source("m.move", source);
    builder.add_local_dep(
        "MoveStdlib",
        &common::framework_dir_path("move-stdlib").to_string_lossy(),
    );
    let path = builder.write_to_temp().expect("package must be written");
    h.publish_package_with_options(
        account,
        path.path(),
        BuildOptions::move_2().set_latest_language(),
    )
}

fn run_unrelated(h: &mut MoveHarness, account: &Account) -> TransactionStatus {
    h.run_entry_function(
        account,
        str::parse(&format!("{ADDR}::m::unrelated")).expect("valid function id"),
        vec![],
        vec![],
    )
}

#[test]
fn bound_rejects_publishing_types_over_it() {
    let (mut h, account) = harness_with_bound(false);
    assert_success!(publish(&mut h, &account, &over_bound_source()));

    let (mut h, account) = harness_with_bound(true);
    assert_vm_status!(
        publish(&mut h, &account, &over_bound_source()),
        StatusCode::TOO_MANY_TYPE_NODES
    );

    let (mut h, account) = harness_with_bound(true);
    assert_success!(publish(&mut h, &account, &at_bound_source()));
}

/// Enabling the bound re-verifies published modules, so a module published with a type over the
/// bound stops loading, including functions that construct no such type. Loading on-chain code
/// that fails verification reports `UNEXPECTED_VERIFIER_ERROR`.
#[test]
fn bound_applies_to_modules_published_before_it() {
    let (mut h, account) = harness_with_bound(false);
    assert_success!(publish(&mut h, &account, &over_bound_source()));
    assert_success!(run_unrelated(&mut h, &account));

    enable_bound(&mut h);
    assert_vm_status!(
        run_unrelated(&mut h, &account),
        StatusCode::UNEXPECTED_VERIFIER_ERROR
    );
}
