// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    check_complexity::check_module_complexity,
    file_format::{
        empty_module, CompiledModule, FieldDefinition, IdentifierIndex, ModuleHandleIndex,
        Signature, SignatureIndex, SignatureToken, StructDefinition, StructDefinitionIndex,
        StructFieldInformation, StructHandle, StructHandleIndex, StructTypeParameter,
        StructVariantHandle, StructVariantHandleIndex, StructVariantInstantiation, TypeSignature,
        VariantDefinition, VariantFieldHandle, VariantFieldHandleIndex, VariantFieldInstantiation,
    },
};
use move_core_types::{ability::AbilitySet, identifier::Identifier, vm_status::StatusCode};

const NUM_TY_ARGS: usize = 8;
const NUM_VARIANTS: u16 = 4;

/// Cost of a signature with `NUM_TY_ARGS` primitive types (8 units per type node).
const TY_ARGS_SIGNATURE_COST: u64 = 8 * NUM_TY_ARGS as u64;

/// Builds a module with an enum `E<phantom T0, ..>` and `num_insts` entries in each of the struct
/// variant and variant field instantiation tables, all instantiated with the same signature.
fn module_with_variant_instantiations(num_insts: u16) -> CompiledModule {
    let mut module = empty_module();

    let enum_name = IdentifierIndex(module.identifiers.len() as u16);
    module.identifiers.push(Identifier::new("E").unwrap());
    let field_name = IdentifierIndex(module.identifiers.len() as u16);
    module.identifiers.push(Identifier::new("f").unwrap());
    let variant_names_start = module.identifiers.len() as u16;
    for variant in 0..NUM_VARIANTS {
        module
            .identifiers
            .push(Identifier::new(format!("V{variant}")).unwrap());
    }

    module.struct_handles.push(StructHandle {
        module: ModuleHandleIndex(0),
        name: enum_name,
        abilities: AbilitySet::EMPTY,
        type_parameters: vec![
            StructTypeParameter {
                constraints: AbilitySet::EMPTY,
                is_phantom: true,
            };
            NUM_TY_ARGS
        ],
    });
    module.struct_defs.push(StructDefinition {
        struct_handle: StructHandleIndex(0),
        field_information: StructFieldInformation::DeclaredVariants(
            (0..NUM_VARIANTS)
                .map(|variant| VariantDefinition {
                    name: IdentifierIndex(variant_names_start + variant),
                    fields: vec![FieldDefinition {
                        name: field_name,
                        signature: TypeSignature(SignatureToken::U8),
                    }],
                })
                .collect(),
        ),
    });

    let ty_args = SignatureIndex(module.signatures.len() as u16);
    module
        .signatures
        .push(Signature(vec![SignatureToken::U64; NUM_TY_ARGS]));

    for variant in 0..NUM_VARIANTS {
        module.struct_variant_handles.push(StructVariantHandle {
            struct_index: StructDefinitionIndex(0),
            variant,
        });
    }
    module.variant_field_handles.push(VariantFieldHandle {
        struct_index: StructDefinitionIndex(0),
        variants: (0..NUM_VARIANTS).collect(),
        field: 0,
    });

    for idx in 0..num_insts {
        module
            .struct_variant_instantiations
            .push(StructVariantInstantiation {
                handle: StructVariantHandleIndex(idx % NUM_VARIANTS),
                type_parameters: ty_args,
            });
        module
            .variant_field_instantiations
            .push(VariantFieldInstantiation {
                handle: VariantFieldHandleIndex(0),
                type_parameters: ty_args,
            });
    }
    module
}

#[test]
fn variant_instantiation_tables_are_charged_per_entry() {
    let num_insts = 100;
    let module = module_with_variant_instantiations(num_insts);

    let without_tables = check_module_complexity(&module, u64::MAX, false).unwrap();
    let with_tables = check_module_complexity(&module, u64::MAX, true).unwrap();
    assert_eq!(
        with_tables - without_tables,
        2 * num_insts as u64 * TY_ARGS_SIGNATURE_COST
    );
}

#[test]
fn variant_instantiation_tables_do_not_affect_modules_without_enums() {
    let module = empty_module();
    assert_eq!(
        check_module_complexity(&module, u64::MAX, false).unwrap(),
        check_module_complexity(&module, u64::MAX, true).unwrap(),
    );
}

#[test]
fn variant_instantiation_tables_exhaust_budget() {
    let module = module_with_variant_instantiations(1000);
    let budget = check_module_complexity(&module, u64::MAX, false).unwrap();

    assert_eq!(
        check_module_complexity(&module, budget, false).unwrap(),
        budget
    );
    assert_eq!(
        check_module_complexity(&module, budget, true)
            .unwrap_err()
            .major_status(),
        StatusCode::PROGRAM_TOO_COMPLEX
    );
}
