// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! `string_utils::format1` allocates its complete output before the VM charges the returned
//! `String`. Repeating a struct's long type tag makes the output much larger than its input.

use crate::{assert_success, tests::common, MoveHarness};
use aptos_framework::BuildOptions;
use aptos_package_builder::PackageBuilder;
use aptos_transaction_simulation::Account;
use aptos_types::{
    account_address::AccountAddress,
    move_utils::MemberId,
    transaction::{AuxiliaryInfo, ExecutionStatus, TransactionStatus},
};
use move_core_types::vm_status::StatusCode;
use serde::Deserialize;

const ADDR: &str = "0x1234567890abcdef1234567890abcdef1234567890abcdef1234567890abcdef";
const N: u64 = 128;
// Seven S nodes and eight u8 leaves cost 4,594 pseudo-gas for the element tag;
// vector and string_utils::Cons/NIL wrappers bring the total to 4,989, below 5,000.
const PHANTOM_DEPTH: usize = 3;

fn module_name() -> String {
    format!("M{}", "m".repeat(179))
}

fn struct_name() -> String {
    format!("S{}", "s".repeat(229))
}

fn phantom_type(depth: usize, struct_name: &str) -> String {
    if depth == 0 {
        "u8".to_string()
    } else {
        let child = phantom_type(depth - 1, struct_name);
        format!("{struct_name}<{child}, {child}>")
    }
}

fn module_source() -> String {
    let module_name = module_name();
    let struct_name = struct_name();
    let ty = phantom_type(PHANTOM_DEPTH, &struct_name);
    let padding = "p".repeat(4096);
    format!(
        r#"
module {ADDR}::{module_name} {{
    use aptos_std::string_utils;
    use std::string;

    struct {struct_name}<phantom A, phantom B> has copy, drop, store {{ marker: u8 }}
    struct Output has key {{ len: u64 }}

    fun build(n: u64): vector<{ty}> {{
        let values = vector[];
        for (i in 0..n) {{
            values.push_back({ty} {{ marker: 0 }});
        }};
        values
    }}

    public entry fun build_only(n: u64) {{
        build(n);
    }}

    public entry fun format(s: &signer, n: u64) {{
        let formatted = string_utils::format1(&b"{{}}", build(n));
        move_to(s, Output {{ len: string::length(&formatted) }});
    }}

    // Publication charges complexity against compiled module bytes. This uncalled function
    // raises that independent budget without affecting the formatting transaction.
    public fun publication_padding(): vector<u8> {{ b"{padding}" }}
}}
"#
    )
}

#[derive(Deserialize)]
struct Output {
    len: u64,
}

fn entry(fun: &str) -> MemberId {
    format!("{}::{}::{}", ADDR, module_name(), fun)
        .parse()
        .expect("valid function id")
}

fn profiled_call(
    h: &mut MoveHarness,
    acc: &Account,
    fun: &str,
) -> (TransactionStatus, u64, u64, u64, bool) {
    let txn = h.create_entry_function(acc, entry(fun), vec![], vec![bcs::to_bytes(&N).unwrap()]);
    let (status, gas_log, gas_used, _) =
        h.evaluate_gas_with_profiler_and_status_signed(txn, &AuxiliaryInfo::default());
    // The public aggregator derives this operation name from a CallNative gas event.
    let saw_format_native = gas_log
        .exec_io
        .aggregate_gas_events()
        .ops
        .iter()
        .any(|(op, hits, _)| op.starts_with("0x1::string_utils::native_format_list") && *hits == 1);
    (
        status,
        u64::from(gas_log.peak_memory_usage),
        u64::from(gas_log.exec_io.execution_gas),
        gas_used,
        saw_format_native,
    )
}

#[test]
fn format_type_tag_allocates_output_before_return_charge() {
    std::thread::Builder::new()
        .name("format-type-tag-test".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(format_type_tag_test_body)
        .expect("test thread")
        .join()
        .expect("format type tag test");
}

fn format_type_tag_test_body() {
    let mut h = MoveHarness::new();
    let publisher = h.new_account_at(AccountAddress::from_hex_literal(ADDR).unwrap());

    let mut builder = PackageBuilder::new("FormatTypeTagMemory");
    builder.add_source("format_type_tag_memory.move", &module_source());
    builder.add_local_dep(
        "AptosStdlib",
        &common::framework_dir_path("aptos-stdlib").to_string_lossy(),
    );
    let package = builder.write_to_temp().expect("temporary Move package");
    assert_success!(h.publish_package_with_options(
        &publisher,
        package.path(),
        BuildOptions::move_2().set_latest_language(),
    ));

    let (input_status, input_peak, input_gas, _, _) =
        profiled_call(&mut h, &publisher, "build_only");
    assert_success!(input_status);

    let (format_status, _, format_gas, _, saw_format_native) =
        profiled_call(&mut h, &publisher, "format");
    assert_success!(format_status);
    assert!(saw_format_native);
    let output: Output = bcs::from_bytes(
        &h.read_resource_raw(
            publisher.address(),
            format!("{}::{}::Output", ADDR, module_name())
                .parse()
                .unwrap(),
        )
        .expect("formatted length resource"),
    )
    .unwrap();

    // The full output is produced by a single native call. Keep the fixture small while
    // establishing a wide gap between live input and returned bytes.
    let quota = input_peak + 4_000;
    assert!(
        output.len > quota * 2,
        "output={}, input_peak={}, quota={}",
        output.len,
        input_peak,
        quota,
    );
    assert!(format_gas > input_gas);

    h.modify_gas_schedule(|gas_params| gas_params.vm.txn.memory_quota = quota.into());
    let caller = h.new_account_at(AccountAddress::from_hex_literal("0xface").unwrap());
    let (control_status, control_peak, _, _, _) = profiled_call(&mut h, &caller, "build_only");
    assert_success!(control_status);
    assert!(control_peak < quota);

    let (status, failed_peak, failed_gas, failed_total_gas, saw_failed_format_native) =
        profiled_call(&mut h, &caller, "format");
    assert!(matches!(
        status,
        TransactionStatus::Keep(ExecutionStatus::MiscellaneousError(Some(
            StatusCode::MEMORY_LIMIT_EXCEEDED
        )))
    ));
    assert_eq!(failed_peak, quota);
    assert!(saw_failed_format_native);
    eprintln!(
        "format1 output={} bytes, input peak={} abstract units, quota={}, input execution gas={}, successful execution gas={}, failed execution gas={}, failed transaction gas={}, failed transaction {:.1} bytes/external gas, incremental >= {:.1} bytes/external gas",
        output.len,
        input_peak,
        quota,
        input_gas,
        format_gas,
        failed_gas,
        failed_total_gas,
        output.len as f64 / failed_total_gas as f64,
        output.len as f64 * 1_000_000.0 / (format_gas - input_gas) as f64,
    );
}
