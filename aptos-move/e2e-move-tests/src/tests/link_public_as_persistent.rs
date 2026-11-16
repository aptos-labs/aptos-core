// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{assert_success, assert_vm_status, MoveHarness};
use aptos_cached_packages::aptos_stdlib::{self, aptos_account_transfer};
use aptos_framework::{BuildOptions, BuiltPackage};
use aptos_language_e2e_tests::{
    account::Account,
    executor::{ExecutorMode, FakeExecutor},
};
use aptos_package_builder::PackageBuilder;
use aptos_types::{
    account_address::AccountAddress,
    on_chain_config::TimedFeatureFlag,
    transaction::{SignedTransaction, TransactionPayload, TransactionStatus},
};
use move_binary_format::{file_format::FunctionAttribute, CompiledModule};
use move_core_types::vm_status::StatusCode;
use std::path::Path;

const OLD_LIB: &str = r#"
module 0xc0de::old_lib {
    public fun id(x: u64): u64 { x }
}
"#;

const SCRIPT: &str = r#"
script {
    fun main(_account: &signer) {
        assert!(0xc0de::old_lib::id(7) == 7, 1);
    }
}
"#;

/// Number of scripts at the end of each block.
const SCRIPTS: usize = 12;
/// Numbers of transfers between the upgrade and the scripts, delaying the scripts.
const FILLERS: [usize; 4] = [0, 10, 50, 200];
/// Number of parallel executions of each block.
const RUNS: usize = 5;

fn package_builder(name: &str, source: &str) -> PackageBuilder {
    let mut builder = PackageBuilder::new(name);
    builder.add_source("source.move", source);
    builder
}

fn build(path: &Path) -> BuiltPackage {
    BuiltPackage::build(path.to_owned(), BuildOptions::default()).unwrap()
}

/// Returns a payload publishing `package` with the module's own function handles set to exactly
/// `attributes`. The compiler always adds `persistent` to public functions, so this has to patch
/// the bytecode.
fn publish_with_attributes(
    package: &BuiltPackage,
    attributes: &[FunctionAttribute],
) -> TransactionPayload {
    let code = package
        .extract_code()
        .iter()
        .map(|bytes| {
            let mut module = CompiledModule::deserialize(bytes).unwrap();
            let self_handle = module.self_module_handle_idx;
            for handle in &mut module.function_handles {
                if handle.module == self_handle {
                    handle.attributes = attributes.to_vec();
                }
            }
            let mut patched = vec![];
            module.serialize(&mut patched).unwrap();
            patched
        })
        .collect();
    let metadata = bcs::to_bytes(&package.extract_metadata().unwrap()).unwrap();
    aptos_stdlib::code_publish_package_txn(metadata, code)
}

/// Publishes `old_lib` v1, where `id` has no attributes, and runs a script calling `id`. Returns
/// the publisher, the script, and the payload upgrading `old_lib` to v2: the same code, but `id`
/// has `module_lock` and not `persistent`.
fn publish_v1_and_run_script(h: &mut MoveHarness) -> (Account, Vec<u8>, TransactionPayload) {
    let publisher = h.new_account_at(AccountAddress::from_hex_literal("0xc0de").unwrap());

    // Directories must outlive the packages: package metadata is read from disk.
    let old_lib_dir = package_builder("OldLib", OLD_LIB).write_to_temp().unwrap();
    let mut script_builder = package_builder("Script", SCRIPT);
    script_builder.add_local_dep("OldLib", &old_lib_dir.path().to_string_lossy());
    let script_dir = script_builder.write_to_temp().unwrap();

    let old_lib = build(old_lib_dir.path());
    let script = build(script_dir.path())
        .extract_script_code()
        .pop()
        .unwrap();

    assert_success!(h.run_transaction_payload(&publisher, publish_with_attributes(&old_lib, &[])));
    let caller = h.new_account_with_key_pair();
    let txn = h.create_script(&caller, script.clone(), vec![], vec![]);
    assert_success!(h.run(txn));

    let upgrade = publish_with_attributes(&old_lib, &[FunctionAttribute::ModuleLock]);
    (publisher, script, upgrade)
}

/// Publishes `old_lib` v1 and runs a script calling it. Then upgrades `old_lib` to v2 and returns
/// the status of the same script, run in a later block.
fn run_script_after_upgrade(link_public_as_persistent: bool) -> TransactionStatus {
    let mut h = MoveHarness::new();
    h.set_timed_feature(
        TimedFeatureFlag::LinkPublicAsPersistent,
        link_public_as_persistent,
    );
    let (publisher, script, upgrade) = publish_v1_and_run_script(&mut h);
    assert_success!(h.run_transaction_payload(&publisher, upgrade));

    let caller = h.new_account_with_key_pair();
    let txn = h.create_script(&caller, script, vec![], vec![]);
    h.run(txn)
}

#[test]
fn script_links_after_upgrade_adds_attributes() {
    assert_success!(run_script_after_upgrade(true));
}

#[test]
fn script_fails_to_link_after_upgrade_when_disabled() {
    assert_vm_status!(run_script_after_upgrade(false), StatusCode::LINKER_ERROR);
}

/// With the flag disabled, the per-block script cache must behave exactly as before this change:
/// once a script links successfully within a block, later calls to the same script in that block
/// reuse the cached link, even if a dependency is upgraded afterwards. Upgrading to a binary with
/// this fix must be a no-op while the flag is off, since staged rollout and historical replay
/// depend on it.
#[test]
fn script_cache_preserved_in_same_block_while_disabled() {
    let mut h = MoveHarness::new();
    h.set_timed_feature(TimedFeatureFlag::LinkPublicAsPersistent, false);
    let (publisher, script, upgrade) = publish_v1_and_run_script(&mut h);
    let upgrade = h.create_transaction_payload(&publisher, upgrade);

    let caller_before = h.new_account_with_key_pair();
    let script_before = h.create_script(&caller_before, script.clone(), vec![], vec![]);
    let caller_after = h.new_account_with_key_pair();
    let script_after = h.create_script(&caller_after, script, vec![], vec![]);

    // All in one block: the script links against v1 first, caching the result. The upgrade then
    // adds `module_lock` to `id`, and the same script runs again.
    let block = vec![script_before, upgrade, script_after];
    let outputs = h.executor.execute_block(block).unwrap();
    for (i, output) in outputs.iter().enumerate() {
        assert_success!(output.status().clone(), "transaction {}", i);
    }
}

/// Returns the block [upgrade, `fillers` transfers, scripts].
fn make_block(
    h: &mut MoveHarness,
    upgrade: &SignedTransaction,
    script: &[u8],
    fillers: usize,
) -> Vec<SignedTransaction> {
    let mut block = vec![upgrade.clone()];
    for _ in 0..fillers {
        let (from, to) = (h.new_account_with_key_pair(), h.new_account_with_key_pair());
        block.push(h.create_transaction_payload(&from, aptos_account_transfer(*to.address(), 1)));
    }
    for _ in 0..SCRIPTS {
        let account = h.new_account_with_key_pair();
        block.push(h.create_script(&account, script.to_vec(), vec![], vec![]));
    }
    block
}

#[test]
fn parallel_execution_is_deterministic() {
    let mut h = MoveHarness::new_with_executor(
        FakeExecutor::from_head_genesis().set_executor_mode(ExecutorMode::ParallelOnly),
    );
    h.set_timed_feature(TimedFeatureFlag::LinkPublicAsPersistent, true);
    let (publisher, script, upgrade) = publish_v1_and_run_script(&mut h);
    let upgrade = h.create_transaction_payload(&publisher, upgrade);

    // Depending on the number of fillers and on thread timing, scripts may be executed before or
    // after the upgrade commits. Outputs must not depend on it.
    for fillers in FILLERS {
        let block = make_block(&mut h, &upgrade, &script, fillers);
        let first = h.executor.execute_block(block.clone()).unwrap();
        for output in &first {
            assert_success!(output.status().clone(), "{} fillers", fillers);
        }
        for run in 1..RUNS {
            let outputs = h.executor.execute_block(block.clone()).unwrap();
            assert!(
                first == outputs,
                "{} fillers: parallel runs 0 and {} committed different outputs",
                fillers,
                run
            );
        }
    }
}
