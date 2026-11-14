// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Constructed-type bound tests kept as unit tests rather than transactional tests:
//! - Written out in `.masm`, their signatures would be tens of KB on a single line: 128 function
//!   types of 31 nodes each, instantiated with a 121-node type argument.
//! - `expanded_generic_returns_rejected_before_materialization` also checks the result with the
//!   bound off, which the transactional test harness cannot configure.
//!
//! Boundary tests live in `transactional-tests/tests/constructed_type_bound`.

use move_binary_format::file_format::{
    empty_script, AddressIdentifierIndex, Bytecode, CompiledScript, FunctionHandle,
    FunctionHandleIndex, FunctionInstantiation, FunctionInstantiationIndex, IdentifierIndex,
    ModuleHandle, ModuleHandleIndex, Signature, SignatureIndex, SignatureToken as ST,
};
use move_bytecode_verifier::{verify_script_with_config, VerifierConfig};
use move_core_types::{
    ability::AbilitySet, account_address::AccountAddress, function::ClosureMask,
    identifier::Identifier, vm_status::StatusCode,
};

fn bounded_config() -> VerifierConfig {
    VerifierConfig {
        max_per_fun_meter_units: Some(80_000_000),
        max_per_mod_meter_units: Some(80_000_000),
        ..VerifierConfig::production_testing()
    }
}

fn unbounded_config() -> VerifierConfig {
    VerifierConfig {
        max_constructed_type_nodes: None,
        max_constructed_type_depth: None,
        ..bounded_config()
    }
}

/// A function type with `params` `u8` parameters, which has `params + 1` nodes.
fn fn_ty(params: usize) -> ST {
    ST::Function(vec![ST::U8; params], vec![], AbilitySet::FUNCTIONS)
}

/// A script importing `0x1::M::f<T>(params): returns`, instantiated with `type_arg`.
fn script_with_generic_import(params: Vec<ST>, returns: Vec<ST>, type_arg: ST) -> CompiledScript {
    let mut script = empty_script();
    script.address_identifiers.push(AccountAddress::ONE);
    script
        .identifiers
        .push(Identifier::new("M").expect("valid identifier"));
    script
        .identifiers
        .push(Identifier::new("f").expect("valid identifier"));
    script.module_handles.push(ModuleHandle {
        address: AddressIdentifierIndex(0),
        name: IdentifierIndex(0),
    });
    let parameters = signature_index(&mut script, params);
    let return_ = signature_index(&mut script, returns);
    let type_parameters = signature_index(&mut script, vec![type_arg]);
    script.function_handles.push(FunctionHandle {
        module: ModuleHandleIndex(0),
        name: IdentifierIndex(1),
        parameters,
        return_,
        type_parameters: vec![AbilitySet::EMPTY],
        access_specifiers: None,
        attributes: vec![],
    });
    script.function_instantiations.push(FunctionInstantiation {
        handle: FunctionHandleIndex(0),
        type_parameters,
    });
    script
}

/// Returns the index of `tys` in the signature pool, adding it if absent.
fn signature_index(script: &mut CompiledScript, tys: Vec<ST>) -> SignatureIndex {
    let signature = Signature(tys);
    let position = match script.signatures.iter().position(|sig| *sig == signature) {
        Some(position) => position,
        None => {
            script.signatures.push(signature);
            script.signatures.len() - 1
        },
    };
    SignatureIndex(position as u16)
}

/// Calls `f<type_arg>()` `calls` times and pops all results.
fn call_script(returns: Vec<ST>, type_arg: ST, calls: usize) -> CompiledScript {
    let pops = returns.len() * calls;
    let mut script = script_with_generic_import(vec![], returns, type_arg);
    script.code.code = [
        vec![Bytecode::CallGeneric(FunctionInstantiationIndex(0)); calls],
        vec![Bytecode::Pop; pops],
        vec![Bytecode::Ret],
    ]
    .concat();
    script
}

/// Packs `f<type_arg>` as a closure capturing nothing and pops it.
fn closure_script(params: Vec<ST>, returns: Vec<ST>, type_arg: ST) -> CompiledScript {
    let mut script = script_with_generic_import(params, returns, type_arg);
    script.code.code = vec![
        Bytecode::PackClosureGeneric(FunctionInstantiationIndex(0), ClosureMask::new(0)),
        Bytecode::Pop,
        Bytecode::Ret,
    ];
    script
}

fn script_status(config: &VerifierConfig, script: &CompiledScript) -> Option<StatusCode> {
    verify_script_with_config(config, script)
        .err()
        .map(|err| err.major_status())
}

#[test]
fn expanded_generic_returns_rejected_before_materialization() {
    // Each return instantiates to 1 + 30 * 121 nodes.
    let generic_return = ST::Function(
        vec![ST::TypeParameter(0); 15],
        vec![ST::TypeParameter(0); 15],
        AbilitySet::FUNCTIONS,
    );
    let script = call_script(vec![generic_return; 128], fn_ty(120), 6);
    assert_eq!(
        script_status(&bounded_config(), &script),
        Some(StatusCode::TOO_MANY_TYPE_NODES)
    );
    assert_eq!(
        script_status(&unbounded_config(), &script),
        Some(StatusCode::CONSTRAINT_NOT_SATISFIED)
    );
}

#[test]
fn expanded_closure_type_rejected_before_materialization() {
    let generic_fn = ST::Function(
        vec![ST::TypeParameter(0); 15],
        vec![ST::TypeParameter(0); 15],
        AbilitySet::FUNCTIONS,
    );
    let script = closure_script(
        vec![generic_fn.clone(); 128],
        vec![generic_fn; 128],
        fn_ty(120),
    );
    assert_eq!(
        script_status(&bounded_config(), &script),
        Some(StatusCode::TOO_MANY_TYPE_NODES)
    );
}
