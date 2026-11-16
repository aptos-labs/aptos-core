// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{assert_success, MoveHarness};
use aptos_language_e2e_tests::account::Account;
use aptos_package_builder::PackageBuilder;
use aptos_types::{
    account_address::AccountAddress,
    on_chain_config::{FeatureFlag, TimedFeatureFlag},
    transaction::{ExecutionStatus, Script, TransactionPayload, TransactionStatus},
};
use move_binary_format::{
    check_complexity::{check_script_complexity, complexity_budget},
    file_format::{
        empty_script, empty_script_with_dependencies, Bytecode, CompiledScript,
        FieldInstantiationIndex, FunctionHandle, FunctionHandleIndex, FunctionInstantiation,
        IdentifierIndex, ModuleHandleIndex, Signature, SignatureIndex, SignatureToken,
        StructDefInstantiationIndex, StructVariantInstantiationIndex,
        VariantFieldInstantiationIndex,
    },
    file_format_common::VERSION_DEFAULT,
};
use move_core_types::{ability::AbilitySet, identifier::Identifier, vm_status::StatusCode};
use test_case::test_case;

const MODULE_ADDRESS: &str = "0xcafe";
const MODULE_NAME: &str = "m";
const NUM_FUNCTIONS: usize = 32;
const NUM_TY_PARAMS: usize = 32;

fn module_address() -> AccountAddress {
    AccountAddress::from_hex_literal(MODULE_ADDRESS).expect("module address is valid")
}

fn new_harness(enable_lazy_loading: bool, check_enabled: bool) -> MoveHarness {
    let mut harness = MoveHarness::new_testnet();
    if enable_lazy_loading {
        harness.enable_features(vec![FeatureFlag::ENABLE_LAZY_LOADING], vec![]);
    } else {
        harness.enable_features(vec![], vec![FeatureFlag::ENABLE_LAZY_LOADING]);
    }
    harness.set_timed_feature(TimedFeatureFlag::ScriptComplexityCheck, check_enabled);
    harness
}

fn publish_generic_functions(harness: &mut MoveHarness, account: &Account) {
    let ty_params = (0..NUM_TY_PARAMS)
        .map(|idx| format!("T{idx}"))
        .collect::<Vec<_>>()
        .join(", ");
    let functions = (0..NUM_FUNCTIONS)
        .map(|idx| format!("public fun f{idx}<{ty_params}>() {{}}"))
        .collect::<Vec<_>>()
        .join("\n");

    let mut builder = PackageBuilder::new("GenericFunctions");
    builder.add_source(
        "m.move",
        &format!("module {MODULE_ADDRESS}::{MODULE_NAME} {{\n{functions}\n}}"),
    );
    let path = builder
        .write_to_temp()
        .expect("package is written to a temporary directory");
    assert_success!(harness.publish_package(account, path.path()));
}

/// Returns a script that only returns, but whose instantiation table pairs each of the first
/// `num_functions` functions with each of `num_signatures` distinct signatures. Every signature
/// has `NUM_TY_PARAMS` function types with `num_fun_ty_args` arguments each.
fn script_with_instantiations(
    num_functions: usize,
    num_signatures: usize,
    num_fun_ty_args: usize,
) -> CompiledScript {
    let mut script = empty_script_with_dependencies([MODULE_NAME]);
    script.version = VERSION_DEFAULT;
    script.address_identifiers[0] = module_address();

    for sig_idx in 0..num_signatures {
        let fun_ty_args = (0..num_fun_ty_args)
            .map(|arg_idx| {
                if arg_idx == sig_idx {
                    SignatureToken::U64
                } else {
                    SignatureToken::U8
                }
            })
            .collect::<Vec<_>>();
        let fun_ty = SignatureToken::Function(fun_ty_args, vec![], AbilitySet::PUBLIC_FUNCTIONS);
        script
            .signatures
            .push(Signature(vec![fun_ty; NUM_TY_PARAMS]));
    }

    for fun_idx in 0..num_functions {
        script.function_handles.push(FunctionHandle {
            module: ModuleHandleIndex(0),
            name: IdentifierIndex(script.identifiers.len() as u16),
            parameters: SignatureIndex(0),
            return_: SignatureIndex(0),
            type_parameters: vec![AbilitySet::EMPTY; NUM_TY_PARAMS],
            access_specifiers: None,
            attributes: vec![],
        });
        script.identifiers.push(
            Identifier::new(format!("f{fun_idx}")).expect("function name is a valid identifier"),
        );
    }

    script.function_instantiations = (1..=num_signatures)
        .flat_map(|sig_idx| {
            (0..num_functions).map(move |fun_idx| FunctionInstantiation {
                handle: FunctionHandleIndex(fun_idx as u16),
                type_parameters: SignatureIndex(sig_idx as u16),
            })
        })
        .collect();
    script
}

fn serialize(script: &CompiledScript) -> Vec<u8> {
    let mut bytes = vec![];
    script.serialize(&mut bytes).expect("script serializes");
    bytes
}

fn complexity(script: &CompiledScript) -> u64 {
    check_script_complexity(script, u64::MAX).expect("an unlimited budget is never exceeded")
}

fn run_script(harness: &mut MoveHarness, account: &Account, code: Vec<u8>) -> TransactionStatus {
    harness.run_transaction_payload(
        account,
        TransactionPayload::Script(Script::new(code, vec![], vec![])),
    )
}

/// Runs a script over the complexity budget and one within it, returning their statuses.
fn run_scripts(
    enable_lazy_loading: bool,
    check_enabled: bool,
) -> (TransactionStatus, TransactionStatus) {
    let mut harness = new_harness(enable_lazy_loading, check_enabled);
    let account = harness.new_account_at(module_address());
    publish_generic_functions(&mut harness, &account);

    let over_budget = script_with_instantiations(NUM_FUNCTIONS, 4, 127);
    let over_budget_code = serialize(&over_budget);
    assert!(complexity(&over_budget) > complexity_budget(over_budget_code.len()));
    let within_budget = script_with_instantiations(1, 1, 1);
    let within_budget_code = serialize(&within_budget);
    assert!(complexity(&within_budget) <= complexity_budget(within_budget_code.len()));

    (
        run_script(&mut harness, &account, over_budget_code),
        run_script(&mut harness, &account, within_budget_code),
    )
}

#[test_case(true; "lazy_loading")]
#[test_case(false; "eager_loading")]
fn script_complexity_is_not_checked_before_activation(enable_lazy_loading: bool) {
    let (over_budget, within_budget) = run_scripts(enable_lazy_loading, false);
    assert_success!(over_budget);
    assert_success!(within_budget);
}

#[test_case(true; "lazy_loading")]
#[test_case(false; "eager_loading")]
fn script_over_complexity_budget_is_rejected(enable_lazy_loading: bool) {
    let (over_budget, within_budget) = run_scripts(enable_lazy_loading, true);
    assert_eq!(
        over_budget,
        TransactionStatus::Keep(ExecutionStatus::MiscellaneousError(Some(
            StatusCode::PROGRAM_TOO_COMPLEX
        )))
    );
    assert_success!(within_budget);
}

/// A script instruction that refers to a module-only table fails with the same status whether or
/// not the complexity check runs first.
#[test_case(true, true; "lazy_loading_check_enabled")]
#[test_case(true, false; "lazy_loading_check_disabled")]
#[test_case(false, true; "eager_loading_check_enabled")]
#[test_case(false, false; "eager_loading_check_disabled")]
fn module_only_instructions_in_scripts_are_rejected(
    enable_lazy_loading: bool,
    check_enabled: bool,
) {
    let mut harness = new_harness(enable_lazy_loading, check_enabled);
    let account = harness.new_account_at(module_address());
    for instruction in [
        Bytecode::PackGeneric(StructDefInstantiationIndex(0)),
        Bytecode::MoveToGeneric(StructDefInstantiationIndex(0)),
        Bytecode::PackVariantGeneric(StructVariantInstantiationIndex(0)),
        Bytecode::ImmBorrowFieldGeneric(FieldInstantiationIndex(0)),
        Bytecode::ImmBorrowVariantFieldGeneric(VariantFieldInstantiationIndex(0)),
    ] {
        let mut script = empty_script();
        script.version = VERSION_DEFAULT;
        script.code.code = vec![instruction.clone(), Bytecode::Ret];
        assert_eq!(
            run_script(&mut harness, &account, serialize(&script)),
            TransactionStatus::Keep(ExecutionStatus::MiscellaneousError(Some(
                StatusCode::INVALID_OPERATION_IN_SCRIPT
            ))),
            "{instruction:?}"
        );
    }
}
