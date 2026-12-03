// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Conversion pipeline: Bytecode → SSA → instruction fusion → slot allocation.

use super::ssa_conversion::SsaConverter;
use crate::stackless_exec_ir::{FunctionIR, ModuleIR};
use mono_move_core::{Interner, PerturbConfig, PreparedModule, VMResult};
use move_binary_format::{access::ModuleAccess, file_format::FunctionDefinitionIndex};

/// Convert an entire compiled module to stackless IR.
///
/// The module must have passed the bytecode verifier. The conversion relies
/// on the following verifier-guaranteed invariants:
///
/// - **Stack balance**: every pop has a matching push; the stack is empty at
///   basic-block boundaries and `Ret` drains exactly the declared return values.
/// - **Type consistency**: operand types on the stack match what each instruction
///   expects (e.g. `ReadRef` sees a reference, arithmetic operands are the same
///   integer type, `FreezeRef` sees a `&mut`).
/// - **Index bounds**: all pool indices (`StructDefinitionIndex`,
///   `FieldHandleIndex`, `FunctionHandleIndex`, `ConstantPoolIndex`,
///   `SignatureIndex`, variant indices, etc.) are within their respective tables.
/// - **Struct/variant field shape**: `Pack`/`Unpack` target structs with
///   `Declared` fields; variant instructions target `DeclaredVariants` with
///   valid variant and field indices.
/// - **Branch target validity**: every branch offset maps to a valid bytecode
///   position inside the function.
/// - **Local initialization**: locals are assigned via `StLoc` before any
///   `CopyLoc`/`MoveLoc`; `MoveLoc` is not used on an already-moved local.
/// - **Function signature correctness**: the number of arguments on the stack
///   matches the callee's declared parameter count, and return-type signatures
///   are well-formed.
/// - **Type parameter bounds**: `TypeParameter(idx)` indices fall within the
///   type-parameter list of the enclosing generic context.
/// - **Reference safety**: a local is not copied while mutably borrowed, and
///   not moved or overwritten while borrowed at all; a reference to a local
///   comes only from a borrow of that local in this function.
///
/// Fusion and slot allocation skip the passes `perturb` skips.
pub fn translate_module(
    module: PreparedModule,
    interner: &impl Interner,
    perturb: PerturbConfig,
) -> VMResult<ModuleIR> {
    // A `move` closure holds `perturb` by value (zero-sized without debug
    // assertions) instead of a pointer to it.
    let module_ref = &module;
    let functions = module_ref
        .function_defs
        .iter()
        .enumerate()
        .map(move |(def_position, fdef)| {
            let module = module_ref;
            let Some(code) = fdef.code.as_ref() else {
                return Ok(None);
            };
            let handle = module.function_handle_at(fdef.function);
            let name_idx = handle.name;
            let handle_idx = fdef.function;
            let param_types = module.interned_types_at(handle.parameters);
            let local_types = module.interned_types_at(code.locals);
            let num_params = param_types.len() as u16;
            let num_locals = local_types.len() as u16;
            let local_types = param_types
                .iter()
                .chain(local_types.iter())
                .copied()
                .collect::<Vec<_>>();

            // Pass: Bytecode -> Intra-Block SSA -> Fusion
            let converter = SsaConverter::new(local_types, &handle.type_parameters, interner);
            let (ssa, witness) = converter.convert_function(module, &code.code)?;
            let ssa = ssa
                .with_fusion_passes(perturb)?
                .with_test_utils_passes(module)?;

            // Pass: Greedy Slot Allocation (consumes SSA, produces named-slot IR)
            let alloc = super::slot_alloc::allocate_slots(ssa, module, perturb)?;

            Ok(Some(FunctionIR {
                name_idx,
                handle_idx,
                def_idx: FunctionDefinitionIndex(def_position as u16),
                num_params,
                num_locals,
                num_home_slots: alloc.num_home_slots,
                num_transfer_positions: alloc.num_transfer_positions,
                blocks: alloc.blocks,
                home_slot_types: alloc.home_slot_types,
                // Populated by the gas instrumentation pass.
                block_costs: Vec::new(),
                witness,
            }))
        })
        .collect::<VMResult<Vec<_>>>()?;

    Ok(ModuleIR { module, functions })
}
