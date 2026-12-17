// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Full `vector::move_range` transfers leave the source's `Vec` capacity allocated. Retaining
//! each empty source keeps that allocation alive, while the memory tracker charges only its
//! 40-unit vector node. This bounded PoC compares the reported peak quota across transfer counts;
//! it does not assert process RSS, which would be unstable across parallel tests.

use crate::{assert_success, tests::common, MoveHarness};
use aptos_framework::BuildOptions;
use aptos_package_builder::PackageBuilder;
use aptos_transaction_simulation::Account;
use aptos_types::{account_address::AccountAddress, transaction::AuxiliaryInfo};
use move_core_types::value::MoveValue;

const MODULE: &str = "0xbeef::move_range_memory::retain_empty_vectors";
const ELEMENTS: u64 = 2_048;
const FEW_ROUNDS: u64 = 1;
const MANY_ROUNDS: u64 = 32;
// 9.2e9 internal execution gas with the 1e6 internal-to-external scaling factor.
const DEFAULT_EXECUTION_GAS_LIMIT: u64 = 9_200;

fn measure(h: &mut MoveHarness, acc: &Account, rounds: u64) -> (u64, u64, u64) {
    let args = [ELEMENTS, rounds]
        .into_iter()
        .map(|n| {
            MoveValue::U64(n)
                .simple_serialize()
                .expect("u64 serializes")
        })
        .collect();
    let txn = h.create_entry_function(
        acc,
        MODULE.parse().expect("valid function id"),
        vec![],
        args,
    );
    let (status, gas_log, gas_used, _) =
        h.evaluate_gas_with_profiler_and_status_signed(txn, &AuxiliaryInfo::default());
    assert_success!(status);
    (
        u64::from(gas_log.peak_memory_usage),
        gas_used,
        u64::from(gas_log.exec_io.execution_gas),
    )
}

#[test]
fn move_range_retains_capacity_without_charging_it() {
    let mut h = MoveHarness::new();
    let acc = h.new_account_at(AccountAddress::from_hex_literal("0xbeef").expect("valid address"));
    let mut builder = PackageBuilder::new("MoveRangeMemory");
    builder.add_source(
        "move_range_memory",
        include_str!("move_range_memory.data/sources/move_range_memory.move"),
    );
    builder.add_local_dep(
        "MoveStdlib",
        &common::framework_dir_path("move-stdlib").to_string_lossy(),
    );
    let package_dir = builder.write_to_temp().expect("package writes to temp dir");
    assert_success!(h.publish_package_with_options(
        &acc,
        package_dir.path(),
        BuildOptions::move_2().set_latest_language(),
    ));

    // The logical elements cost 2,048 * 32 units. Another 40 units are charged for each
    // emptied vector retained in `retired`; its old 65,536-byte capacity is not charged.
    h.modify_gas_schedule(|params| params.vm.txn.memory_quota = 100_000.into());
    let (few_peak, few_gas, few_execution_gas) = measure(&mut h, &acc, FEW_ROUNDS);
    let (many_peak, many_gas, many_execution_gas) = measure(&mut h, &acc, MANY_ROUNDS);

    assert_eq!(many_peak - few_peak, 40 * (MANY_ROUNDS - FEW_ROUNDS));
    assert!(many_peak < 100_000);
    assert!(many_gas > few_gas);
    assert!(many_execution_gas > few_execution_gas);
    assert!(
        many_gas < DEFAULT_EXECUTION_GAS_LIMIT,
        "32 rounds used {many_gas} external gas, exceeding the {DEFAULT_EXECUTION_GAS_LIMIT} external gas execution budget"
    );
    // 32 empty sources still own at least 2,097,152 capacity bytes at the end of the Move loop.
    let retained_capacity_bytes = MANY_ROUNDS * ELEMENTS * 32;
    let marginal_capacity_bytes = (MANY_ROUNDS - FEW_ROUNDS) * ELEMENTS * 32;
    let marginal_execution_gas = many_execution_gas - few_execution_gas;
    println!(
        "move_range: retained >= {retained_capacity_bytes} bytes of vector capacity with {many_gas} external gas (>= {:.1} bytes/gas); incremental >= {:.1} bytes/gas; peak quota {many_peak}",
        retained_capacity_bytes as f64 / many_gas as f64,
        marginal_capacity_bytes as f64 * 1_000_000.0 / marginal_execution_gas as f64,
    );
}
