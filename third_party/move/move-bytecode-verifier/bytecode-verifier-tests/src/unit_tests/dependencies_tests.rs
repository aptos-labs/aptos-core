// Parts of the file are Copyright (c) The Diem Core Contributors
// Parts of the file are Copyright (c) The Move Contributors
// Parts of the file are Copyright (c) Aptos Foundation
// All Aptos Foundation code and content is licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use move_binary_format::file_format::*;
use move_bytecode_verifier::{dependencies, VerifierConfig};
use move_core_types::{
    ability::AbilitySet, account_address::AccountAddress, identifier::Identifier,
    vm_status::StatusCode,
};

fn mk_script_function_module() -> CompiledModule {
    let m = CompiledModule {
        version: move_binary_format::file_format_common::VERSION_4,
        module_handles: vec![
            // only self module
            ModuleHandle {
                address: AddressIdentifierIndex(0),
                name: IdentifierIndex(0),
            },
        ],
        self_module_handle_idx: ModuleHandleIndex(0),
        identifiers: vec![
            Identifier::new("M").unwrap(),    // Module name
            Identifier::new("fn").unwrap(),   // Function name
            Identifier::new("g_fn").unwrap(), // Generic function name
        ],
        address_identifiers: vec![
            AccountAddress::ZERO, // Module address
        ],
        function_handles: vec![
            // fun fn()
            FunctionHandle {
                module: ModuleHandleIndex(0),
                name: IdentifierIndex(1),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![],
                access_specifiers: None,
                attributes: vec![],
            },
            // fun g_fn<T>()
            FunctionHandle {
                module: ModuleHandleIndex(0),
                name: IdentifierIndex(2),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![AbilitySet::EMPTY],
                access_specifiers: None,
                attributes: vec![],
            },
        ],
        function_defs: vec![
            // public(script)  fun fn() { return; }
            FunctionDefinition {
                function: FunctionHandleIndex(0),
                visibility: Visibility::Public,
                is_entry: true,
                acquires_global_resources: vec![],
                code: Some(CodeUnit {
                    locals: SignatureIndex(0),
                    code: vec![Bytecode::Ret],
                }),
            },
            // public(script) fun g_fn<T>() { return; }
            FunctionDefinition {
                function: FunctionHandleIndex(1),
                visibility: Visibility::Public,
                is_entry: true,
                acquires_global_resources: vec![],
                code: Some(CodeUnit {
                    locals: SignatureIndex(0),
                    code: vec![Bytecode::Ret],
                }),
            },
        ],
        struct_variant_handles: vec![],
        struct_variant_instantiations: vec![],
        variant_field_handles: vec![],
        signatures: vec![
            Signature(vec![]), // void
        ],
        struct_defs: vec![],
        struct_handles: vec![],
        constant_pool: vec![],
        metadata: vec![],
        field_handles: vec![],
        friend_decls: vec![],
        struct_def_instantiations: vec![],
        function_instantiations: vec![],
        field_instantiations: vec![],
        variant_field_instantiations: vec![],
    };
    move_bytecode_verifier::verify_module(&m).unwrap();
    m
}

fn mk_invoking_module(use_generic: bool, valid: bool) -> CompiledModule {
    let call = if use_generic {
        Bytecode::CallGeneric(FunctionInstantiationIndex(0))
    } else {
        Bytecode::Call(FunctionHandleIndex(1))
    };
    let m = CompiledModule {
        version: move_binary_format::file_format_common::VERSION_4,
        module_handles: vec![
            // self module
            ModuleHandle {
                address: AddressIdentifierIndex(0),
                name: IdentifierIndex(0),
            },
            // other module
            ModuleHandle {
                address: AddressIdentifierIndex(0),
                name: IdentifierIndex(2),
            },
        ],
        self_module_handle_idx: ModuleHandleIndex(0),
        identifiers: vec![
            Identifier::new("Test").unwrap(),    // Module name
            Identifier::new("test_fn").unwrap(), // test name
            Identifier::new("M").unwrap(),       // Other Module name
            Identifier::new("fn").unwrap(),      // Other Function name
            Identifier::new("g_fn").unwrap(),    // Other Generic function name
        ],
        address_identifiers: vec![
            AccountAddress::ZERO, // Module address
        ],
        function_handles: vec![
            // Self::test_fn()
            FunctionHandle {
                module: ModuleHandleIndex(0),
                name: IdentifierIndex(1),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![],
                access_specifiers: None,
                attributes: vec![],
            },
            // 0::M::fn()
            FunctionHandle {
                module: ModuleHandleIndex(1),
                name: IdentifierIndex(3),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![],
                access_specifiers: None,
                attributes: vec![],
            },
            // 0::M::g_fn<T>()
            FunctionHandle {
                module: ModuleHandleIndex(1),
                name: IdentifierIndex(4),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![AbilitySet::EMPTY],
                access_specifiers: None,
                attributes: vec![],
            },
        ],
        // 0::M::g_fn<u64>()
        function_instantiations: vec![FunctionInstantiation {
            handle: FunctionHandleIndex(2),
            type_parameters: SignatureIndex(1),
        }],
        function_defs: vec![
            // fun fn() { return; }
            FunctionDefinition {
                function: FunctionHandleIndex(0),
                visibility: Visibility::Public,
                is_entry: valid,
                acquires_global_resources: vec![],
                code: Some(CodeUnit {
                    locals: SignatureIndex(0),
                    code: vec![call, Bytecode::Ret],
                }),
            },
        ],
        struct_variant_handles: vec![],
        struct_variant_instantiations: vec![],
        variant_field_handles: vec![],
        signatures: vec![
            Signature(vec![]),                    // void
            Signature(vec![SignatureToken::U64]), // u64
        ],
        struct_defs: vec![],
        struct_handles: vec![],
        constant_pool: vec![],
        metadata: vec![],
        field_handles: vec![],
        friend_decls: vec![],
        struct_def_instantiations: vec![],
        field_instantiations: vec![],
        variant_field_instantiations: vec![],
    };
    move_bytecode_verifier::verify_module(&m).unwrap();
    m
}

fn mk_invoking_script(use_generic: bool) -> CompiledScript {
    let call = if use_generic {
        Bytecode::CallGeneric(FunctionInstantiationIndex(0))
    } else {
        Bytecode::Call(FunctionHandleIndex(0))
    };
    let s = CompiledScript {
        version: move_binary_format::file_format_common::VERSION_4,
        module_handles: vec![
            // other module
            ModuleHandle {
                address: AddressIdentifierIndex(0),
                name: IdentifierIndex(0),
            },
        ],
        identifiers: vec![
            Identifier::new("M").unwrap(),    // Other Module name
            Identifier::new("fn").unwrap(),   // Other Function name
            Identifier::new("g_fn").unwrap(), // Other Generic function name
        ],
        address_identifiers: vec![
            AccountAddress::ZERO, // Module address
        ],
        function_handles: vec![
            // 0::M::fn()
            FunctionHandle {
                module: ModuleHandleIndex(0),
                name: IdentifierIndex(1),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![],
                access_specifiers: None,
                attributes: vec![],
            },
            // 0::M::g_fn<T>()
            FunctionHandle {
                module: ModuleHandleIndex(0),
                name: IdentifierIndex(2),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![AbilitySet::EMPTY],
                access_specifiers: None,
                attributes: vec![],
            },
        ],
        // 0::M::g_fn<u64>()
        function_instantiations: vec![FunctionInstantiation {
            handle: FunctionHandleIndex(1),
            type_parameters: SignatureIndex(1),
        }],
        type_parameters: vec![],
        parameters: SignatureIndex(0),
        access_specifiers: None,
        code: CodeUnit {
            locals: SignatureIndex(0),
            code: vec![call, Bytecode::Ret],
        },
        signatures: vec![
            Signature(vec![]),                    // void
            Signature(vec![SignatureToken::U64]), // u64
        ],
        struct_handles: vec![],
        constant_pool: vec![],
        metadata: vec![],
    };
    move_bytecode_verifier::verify_script(&s).unwrap();
    s
}

#[test]

// tests the deprecated Script visibility logic for < V5
// tests correct permissible invocation of Script functions
fn deprecated_script_visibility_checks_valid() {
    let script_function_module = mk_script_function_module();
    let deps = &[script_function_module];

    // module uses script functions from script context
    let is_valid = true;
    let non_generic_call_mod = mk_invoking_module(false, is_valid);
    let result =
        dependencies::verify_module(&VerifierConfig::default(), &non_generic_call_mod, deps);
    assert!(result.is_ok());

    let generic_call_mod = mk_invoking_module(true, is_valid);
    let result = dependencies::verify_module(&VerifierConfig::default(), &generic_call_mod, deps);
    assert!(result.is_ok());

    // script uses script functions
    let non_generic_call_script = mk_invoking_script(false);
    let result =
        dependencies::verify_script(&VerifierConfig::default(), &non_generic_call_script, deps);
    assert!(result.is_ok());

    let generic_call_script = mk_invoking_script(true);
    let result =
        dependencies::verify_script(&VerifierConfig::default(), &generic_call_script, deps);
    assert!(result.is_ok());
}

#[test]
// tests the deprecated Script visibility logic for < V5
// tests correct non-permissible invocation of Script functions
fn deprecated_script_visibility_checks_invalid() {
    let script_function_module = mk_script_function_module();
    let deps = &[script_function_module];

    // module uses script functions from script context
    let not_valid = false;
    let non_generic_call_mod = mk_invoking_module(false, not_valid);
    let result =
        dependencies::verify_module(&VerifierConfig::default(), &non_generic_call_mod, deps);
    assert_eq!(
        result.unwrap_err().major_status(),
        StatusCode::CALLED_SCRIPT_VISIBLE_FROM_NON_SCRIPT_VISIBLE,
    );

    let generic_call_mod = mk_invoking_module(true, not_valid);
    let result = dependencies::verify_module(&VerifierConfig::default(), &generic_call_mod, deps);
    assert_eq!(
        result.unwrap_err().major_status(),
        StatusCode::CALLED_SCRIPT_VISIBLE_FROM_NON_SCRIPT_VISIBLE,
    );
}

#[test]
fn use_unpublished_module() {
    // Create a script that imports module 0x42::M (which is not published)
    // but does not call any functions from it
    let script = CompiledScript {
        version: move_binary_format::file_format_common::VERSION_MAX,
        module_handles: vec![ModuleHandle {
            address: AddressIdentifierIndex(0),
            name: IdentifierIndex(0),
        }],
        identifiers: vec![
            Identifier::new("M").unwrap(), // Module name
        ],
        address_identifiers: vec![
            AccountAddress::from_hex_literal("0x42").unwrap(), // Module address
        ],
        function_handles: vec![],
        function_instantiations: vec![],
        type_parameters: vec![],
        parameters: SignatureIndex(0),
        access_specifiers: None,
        code: CodeUnit {
            locals: SignatureIndex(0),
            code: vec![Bytecode::Ret],
        },
        signatures: vec![Signature(vec![])],
        struct_handles: vec![],
        constant_pool: vec![],
        metadata: vec![],
    };

    // Verify the script passes basic verification
    move_bytecode_verifier::verify_script(&script).unwrap();

    // Verify dependency check fails with MISSING_DEPENDENCY when module is not provided
    let result = dependencies::verify_script(&VerifierConfig::default(), &script, &[]);
    assert_eq!(
        result.unwrap_err().major_status(),
        StatusCode::MISSING_DEPENDENCY,
    );
}

fn config_with(public_implies_persistent: bool) -> VerifierConfig {
    VerifierConfig {
        public_implies_persistent,
        ..VerifierConfig::default()
    }
}

/// Returns module `0x0::M` with function `f()` of the given visibility and attributes. Module
/// `0x0::Test` is declared as a friend.
fn mk_attributed_module(
    visibility: Visibility,
    attributes: Vec<FunctionAttribute>,
) -> CompiledModule {
    let m = CompiledModule {
        version: move_binary_format::file_format_common::VERSION_MAX,
        module_handles: vec![ModuleHandle {
            address: AddressIdentifierIndex(0),
            name: IdentifierIndex(0),
        }],
        self_module_handle_idx: ModuleHandleIndex(0),
        identifiers: vec![
            Identifier::new("M").unwrap(),
            Identifier::new("f").unwrap(),
            Identifier::new("Test").unwrap(),
        ],
        address_identifiers: vec![AccountAddress::ZERO],
        function_handles: vec![FunctionHandle {
            module: ModuleHandleIndex(0),
            name: IdentifierIndex(1),
            parameters: SignatureIndex(0),
            return_: SignatureIndex(0),
            type_parameters: vec![],
            access_specifiers: None,
            attributes,
        }],
        function_defs: vec![FunctionDefinition {
            function: FunctionHandleIndex(0),
            visibility,
            is_entry: false,
            acquires_global_resources: vec![],
            code: Some(CodeUnit {
                locals: SignatureIndex(0),
                code: vec![Bytecode::Ret],
            }),
        }],
        struct_variant_handles: vec![],
        struct_variant_instantiations: vec![],
        variant_field_handles: vec![],
        signatures: vec![Signature(vec![])],
        struct_defs: vec![],
        struct_handles: vec![],
        constant_pool: vec![],
        metadata: vec![],
        field_handles: vec![],
        friend_decls: vec![ModuleHandle {
            address: AddressIdentifierIndex(0),
            name: IdentifierIndex(2),
        }],
        struct_def_instantiations: vec![],
        function_instantiations: vec![],
        field_instantiations: vec![],
        variant_field_instantiations: vec![],
    };
    move_bytecode_verifier::verify_module(&m).unwrap();
    m
}

/// Returns module `0x0::Test` calling `0x0::M::f()` through a handle with `persistent` attribute.
fn mk_persistent_caller_module() -> CompiledModule {
    let m = CompiledModule {
        version: move_binary_format::file_format_common::VERSION_MAX,
        module_handles: vec![
            ModuleHandle {
                address: AddressIdentifierIndex(0),
                name: IdentifierIndex(0),
            },
            ModuleHandle {
                address: AddressIdentifierIndex(0),
                name: IdentifierIndex(1),
            },
        ],
        self_module_handle_idx: ModuleHandleIndex(0),
        identifiers: vec![
            Identifier::new("Test").unwrap(),
            Identifier::new("M").unwrap(),
            Identifier::new("test_fn").unwrap(),
            Identifier::new("f").unwrap(),
        ],
        address_identifiers: vec![AccountAddress::ZERO],
        function_handles: vec![
            FunctionHandle {
                module: ModuleHandleIndex(0),
                name: IdentifierIndex(2),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![],
                access_specifiers: None,
                attributes: vec![],
            },
            FunctionHandle {
                module: ModuleHandleIndex(1),
                name: IdentifierIndex(3),
                parameters: SignatureIndex(0),
                return_: SignatureIndex(0),
                type_parameters: vec![],
                access_specifiers: None,
                attributes: vec![FunctionAttribute::Persistent],
            },
        ],
        function_defs: vec![FunctionDefinition {
            function: FunctionHandleIndex(0),
            visibility: Visibility::Private,
            is_entry: false,
            acquires_global_resources: vec![],
            code: Some(CodeUnit {
                locals: SignatureIndex(0),
                code: vec![Bytecode::Call(FunctionHandleIndex(1)), Bytecode::Ret],
            }),
        }],
        struct_variant_handles: vec![],
        struct_variant_instantiations: vec![],
        variant_field_handles: vec![],
        signatures: vec![Signature(vec![])],
        struct_defs: vec![],
        struct_handles: vec![],
        constant_pool: vec![],
        metadata: vec![],
        field_handles: vec![],
        friend_decls: vec![],
        struct_def_instantiations: vec![],
        function_instantiations: vec![],
        field_instantiations: vec![],
        variant_field_instantiations: vec![],
    };
    move_bytecode_verifier::verify_module(&m).unwrap();
    m
}

/// Returns a script calling `0x0::M::f()` through a handle with `persistent` attribute.
fn mk_persistent_caller_script() -> CompiledScript {
    let s = CompiledScript {
        version: move_binary_format::file_format_common::VERSION_MAX,
        module_handles: vec![ModuleHandle {
            address: AddressIdentifierIndex(0),
            name: IdentifierIndex(0),
        }],
        identifiers: vec![Identifier::new("M").unwrap(), Identifier::new("f").unwrap()],
        address_identifiers: vec![AccountAddress::ZERO],
        function_handles: vec![FunctionHandle {
            module: ModuleHandleIndex(0),
            name: IdentifierIndex(1),
            parameters: SignatureIndex(0),
            return_: SignatureIndex(0),
            type_parameters: vec![],
            access_specifiers: None,
            attributes: vec![FunctionAttribute::Persistent],
        }],
        function_instantiations: vec![],
        type_parameters: vec![],
        parameters: SignatureIndex(0),
        access_specifiers: None,
        code: CodeUnit {
            locals: SignatureIndex(0),
            code: vec![Bytecode::Call(FunctionHandleIndex(0)), Bytecode::Ret],
        },
        signatures: vec![Signature(vec![])],
        struct_handles: vec![],
        constant_pool: vec![],
        metadata: vec![],
    };
    move_bytecode_verifier::verify_script(&s).unwrap();
    s
}

#[test]
fn public_function_linked_as_persistent() {
    use FunctionAttribute::*;

    // Definition attributes of public `f`, and the expected linking error when public functions
    // are not (first) and are (second) treated as persistent.
    let cases = [
        (vec![], None, None),
        (vec![Persistent], None, None),
        (vec![ModuleLock], Some(StatusCode::LINKER_ERROR), None),
        (vec![Persistent, ModuleLock], None, None),
    ];
    for (attributes, expected_if_disabled, expected_if_enabled) in cases {
        let deps = &[mk_attributed_module(Visibility::Public, attributes.clone())];
        for (public_implies_persistent, expected) in
            [(false, expected_if_disabled), (true, expected_if_enabled)]
        {
            let config = config_with(public_implies_persistent);

            let result = dependencies::verify_script(&config, &mk_persistent_caller_script(), deps);
            assert_eq!(
                result.err().map(|err| err.major_status()),
                expected,
                "script linking against {:?} with public_implies_persistent = {}",
                attributes,
                public_implies_persistent,
            );

            let result = dependencies::verify_module(&config, &mk_persistent_caller_module(), deps);
            assert_eq!(
                result.err().map(|err| err.major_status()),
                expected,
                "module linking against {:?} with public_implies_persistent = {}",
                attributes,
                public_implies_persistent,
            );
        }
    }
}

#[test]
fn friend_function_not_linked_as_persistent() {
    let deps = &[mk_attributed_module(Visibility::Friend, vec![])];
    for public_implies_persistent in [false, true] {
        let config = config_with(public_implies_persistent);
        let result = dependencies::verify_module(&config, &mk_persistent_caller_module(), deps);
        assert_eq!(
            result.unwrap_err().major_status(),
            StatusCode::LINKER_ERROR,
            "public_implies_persistent = {}",
            public_implies_persistent,
        );
    }
}
