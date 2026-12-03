// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Tests for the static verifier (`verify_function`, `verify_descriptors`).

use mono_move_alloc::GlobalArenaPtr;
use mono_move_core::{
    interner::{FunctionRef, InternedFunctionRef, ModuleId},
    native::{FrameSlot, NativeABI, NativeIdx},
    types::{InternedType, Type, EMPTY_TYPE_LIST, U32_TY, U64_TY},
    value_layout::{FUNCTION_LAYOUT_ID, U32_LAYOUT_ID, U64_LAYOUT_ID, U8_LAYOUT_ID},
    verify_function, CallClosureOp, ClosureFuncRef, Code, CodeOffset as CO,
    DescriptorAndLayoutTables, DescriptorId, FieldValueLayout, FrameLayoutInfo, FrameOffset as FO,
    Function, FunctionDefinitionIndex, FunctionPtr, LayoutFlags, LayoutId, MicroOp,
    ObjectDescriptor, ObjectDescriptorTable, OwnedPointers, PackClosureOp, PointerMap,
    PointerMapBuilder, SafePointEntry, SizedSlot, SortedSafePointEntries, ValueLayout,
    ValueLayoutTable, POINTER_VEC_DESCRIPTOR_ID, TRIVIAL_DESCRIPTOR_ID,
};
use move_core_types::ability::AbilitySet;

/// Tables holding only the reserved descriptors and layouts.
fn trivial_descriptors() -> DescriptorAndLayoutTables {
    DescriptorAndLayoutTables::default()
}

/// Interned function reference for hand-built test functions.
fn test_func_ref() -> InternedFunctionRef {
    static MODULE_ID: ModuleId = ModuleId::new(
        move_core_types::account_address::AccountAddress::ONE,
        GlobalArenaPtr::from_static("test"),
    );
    static FUNC_REF: FunctionRef = FunctionRef {
        module_id: GlobalArenaPtr::from_static(&MODULE_ID),
        func_name: GlobalArenaPtr::from_static("test"),
        ty_args: EMPTY_TYPE_LIST,
    };
    GlobalArenaPtr::from_static(&FUNC_REF)
}

/// Interned `||` function type for hand-built `CallClosure`s.
fn test_closure_ty() -> InternedType {
    static TY: Type = Type::Function {
        args: EMPTY_TYPE_LIST,
        results: EMPTY_TYPE_LIST,
        abilities: AbilitySet::EMPTY,
    };
    GlobalArenaPtr::from_static(&TY)
}

/// A frame layout tracing an 8-byte pointer slot at each of `offsets`.
fn pointer_slots(offsets: &[u32]) -> FrameLayoutInfo {
    FrameLayoutInfo::new(PointerMap::from_slots(offsets.to_vec()).unwrap())
}

/// A minimal well-formed function: one `Return`, param_and_local_sizes_sum 8.
fn minimal_func() -> Function {
    Function {
        func_ref: test_func_ref(),
        def_idx: FunctionDefinitionIndex(0),
        has_module_lock: false,
        is_persistent: false,
        code: Code::from_vec(vec![MicroOp::Return]),
        entry_gas: 0,
        param_slots: vec![],
        param_tys: vec![],
        return_slots: vec![],
        return_tys: EMPTY_TYPE_LIST,
        param_region_size: 0,
        param_and_local_sizes_sum: 8,
        extended_frame_size: 32,
        zero_frame: false,
        frame_layout: FrameLayoutInfo::empty(),
        safe_point_layouts: SortedSafePointEntries::empty(),
    }
}

// ---------------------------------------------------------------------------
// Positive: well-formed programs pass cleanly
// ---------------------------------------------------------------------------

#[test]
fn valid_minimal() {
    let func = minimal_func();
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

#[test]
fn valid_with_arithmetic_and_jumps() {
    use MicroOp::*;

    #[rustfmt::skip]
    let code = vec![
        StoreImm8 { dst: FO(0), imm: 10u64.to_le_bytes() },
        StoreImm8 { dst: FO(8), imm: 1u64.to_le_bytes() },
        SubU64Imm { dst: FO(0), src: FO(0), imm: 1 },
        JumpNotZeroU64 { target: CO(2), src: FO(0), gas_taken: 0, gas_fallthrough: 0 },
        Return,
    ];
    let func = Function {
        code: Code::from_vec(code),
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

#[test]
fn valid_with_vec_and_pointer_slots() {
    use MicroOp::*;

    #[rustfmt::skip]
    let code = vec![
        VecNew { dst: FO(0) },
        SlotBorrow { dst: FO(16), local: FO(0) },
        StoreImm8 { dst: FO(8), imm: 42u64.to_le_bytes() },
        VecPushBack { vec_ref: FO(16), elem: FO(8), elem_size: 8, descriptor_id: POINTER_VEC_DESCRIPTOR_ID },
        Return,
    ];
    let func = Function {
        code: Code::from_vec(code),
        param_and_local_sizes_sum: 32,
        extended_frame_size: 56,
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

#[test]
fn valid_with_safe_point_at_call_closure() {
    use MicroOp::*;

    #[rustfmt::skip]
    let code = vec![
        CallClosure(Box::new(CallClosureOp { closure_src: FO(0), closure_ty: test_closure_ty(), provided_args: vec![] })),
        Return,
    ];
    let func = Function {
        code: Code::from_vec(code),
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        safe_point_layouts: SortedSafePointEntries::new(vec![SafePointEntry {
            code_offset: CO(0),
            layout: pointer_slots(&[8]),
        }]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

// ---------------------------------------------------------------------------
// Frame bounds violations
// ---------------------------------------------------------------------------

#[test]
fn frame_bounds_store_u64() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            StoreImm8 {
                dst: FO(8),
                imm: 0u64.to_le_bytes(),
            },
            Return,
        ]),
        extended_frame_size: 32, // offset 8 lands in metadata [8, 32)
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0].message.contains("overlaps metadata"),
        "{}",
        errors[0]
    );
}

#[test]
fn frame_bounds_mov() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            Move {
                dst: FO(8),
                src: FO(0),
                size: 16,
            },
            Return,
        ]),
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40, // dst [8, 24) overlaps metadata [16, 40)
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors
        .iter()
        .any(|e| e.message.contains("overlaps metadata")));
}

#[test]
fn frame_bounds_fat_ptr_write() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            StoreImm8 {
                dst: FO(0),
                imm: 0u64.to_le_bytes(),
            },
            SlotBorrow {
                dst: FO(8),
                local: FO(0),
            },
            Return,
        ]),
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40, // dst [8, 24) overlaps metadata [16, 40)
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors
        .iter()
        .any(|e| e.message.contains("overlaps metadata")));
}

#[test]
fn frame_bounds_extended_frame_too_small() {
    let func = Function {
        extended_frame_size: 16, // param_and_local_sizes_sum 8 + 24 = 32 > 16
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors
        .iter()
        .any(|e| e.message.contains("extended_frame_size") && e.message.contains("frame_size()")));
}

#[test]
fn origins_table_must_be_empty_or_match_code_length() {
    // Two-entry origins table against one-op code.
    let mut func = minimal_func();
    func.code = Code::with_origins(vec![MicroOp::Return], vec![0, 0]);
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors
        .iter()
        .any(|error| error.message.contains("number of origins")));

    // A table with one entry per micro-op passes.
    func.code = Code::with_origins(vec![MicroOp::Return], vec![0]);
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

// ---------------------------------------------------------------------------
// Pointer slots validation
// ---------------------------------------------------------------------------

#[test]
fn pointer_slots_offset_out_of_bounds() {
    let func = Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[104]), // offset 104 + 8 > extended_frame_size 32
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors
        .iter()
        .any(|e| e.message.contains("exceeds extended_frame_size")));
}

#[test]
fn pointer_slots_overlaps_metadata() {
    let func = Function {
        extended_frame_size: 40,
        zero_frame: true,
        frame_layout: pointer_slots(&[8]), // offset 8 overlaps metadata [8, 32) since param_and_local_sizes_sum = 8
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors
        .iter()
        .any(|e| e.message.contains("overlaps metadata")));
}

#[test]
fn param_and_local_sizes_sum_misaligned() {
    // SAFETY: Arena is alive for the duration of the test.
    let func = Function {
        param_and_local_sizes_sum: 1, // not a multiple of 8
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("8-byte aligned")));
}

#[test]
fn args_size_exceeds_data_size() {
    let func = Function {
        param_region_size: 16, // > param_and_local_sizes_sum 8
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors
        .iter()
        .any(|e| e.message.contains("param_region_size")));
}

// ---------------------------------------------------------------------------
// Jump target out of bounds
// ---------------------------------------------------------------------------

#[test]
fn invalid_jump_target() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            Jump {
                target: CO(5),
                gas: 0,
            }, // only 2 instructions -> 5 >= 2
            Return,
        ]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("jump target")));
}

#[test]
fn invalid_conditional_jump_target() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            StoreImm8 {
                dst: FO(0),
                imm: 0u64.to_le_bytes(),
            },
            JumpNotZeroU64 {
                target: CO(99),
                src: FO(0),
                gas_taken: 0,
                gas_fallthrough: 0,
            },
            Return,
        ]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("jump target")));
}

// ---------------------------------------------------------------------------
// Invalid descriptor ID
// ---------------------------------------------------------------------------

#[test]
fn invalid_descriptor_id() {
    use MicroOp::*;

    let func = Function {
        code: Code::from_vec(vec![
            VecNew { dst: FO(0) },
            SlotBorrow {
                dst: FO(8),
                local: FO(0),
            },
            StoreImm8 {
                dst: FO(24),
                imm: 42u64.to_le_bytes(),
            },
            VecPushBack {
                vec_ref: FO(8),
                elem: FO(24),
                elem_size: 8,
                descriptor_id: DescriptorId(99),
            },
            Return,
        ]),
        param_and_local_sizes_sum: 32,
        extended_frame_size: 56,
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("descriptor_id")));
}

// ---------------------------------------------------------------------------
// Nonzero size checks
// ---------------------------------------------------------------------------

#[test]
fn zero_size_mov() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            Move {
                dst: FO(0),
                src: FO(0),
                size: 0,
            },
            Return,
        ]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("size")));
}

#[test]
fn zero_elem_size_vec_push() {
    use MicroOp::*;

    let func = Function {
        code: Code::from_vec(vec![
            VecNew { dst: FO(0) },
            SlotBorrow {
                dst: FO(8),
                local: FO(0),
            },
            StoreImm8 {
                dst: FO(24),
                imm: 42u64.to_le_bytes(),
            },
            VecPushBack {
                vec_ref: FO(8),
                elem: FO(24),
                elem_size: 0,
                descriptor_id: TRIVIAL_DESCRIPTOR_ID,
            },
            Return,
        ]),
        param_and_local_sizes_sum: 32,
        extended_frame_size: 56,
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("size")));
}

// ---------------------------------------------------------------------------
// Function-level sanity
// ---------------------------------------------------------------------------

#[test]
fn empty_code() {
    let func = Function {
        code: Code::from_vec(vec![]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("non-empty")));
}

#[test]
fn zero_frame_size() {
    let func = Function {
        param_and_local_sizes_sum: 0,
        extended_frame_size: 0,
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("frame_size")));
}

// ---------------------------------------------------------------------------
// Static arithmetic constraints (imm-form ops)
// ---------------------------------------------------------------------------
//
// Unchecked u64 division, remainder, and shift ops require nonzero divisors
// and shift amounts below 64. The verifier rejects violations of these
// lowering invariants.

fn func_with_single_op(op: MicroOp) -> Function {
    Function {
        code: Code::from_vec(vec![op, MicroOp::Return]),
        param_and_local_sizes_sum: 24,
        extended_frame_size: 48,
        ..minimal_func()
    }
}

#[test]
fn div_u64_imm_zero() {
    let func = func_with_single_op(MicroOp::DivU64Imm {
        dst: FO(0),
        src: FO(8),
        imm: 0,
    });
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("division by zero")),
        "expected division-by-zero error, got: {:?}",
        errors
    );
}

#[test]
fn mod_u64_imm_zero() {
    let func = func_with_single_op(MicroOp::ModU64Imm {
        dst: FO(0),
        src: FO(8),
        imm: 0,
    });
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("division by zero")),
        "expected division-by-zero error, got: {:?}",
        errors
    );
}

#[test]
fn div_u64_imm_nonzero_ok() {
    let func = func_with_single_op(MicroOp::DivU64Imm {
        dst: FO(0),
        src: FO(8),
        imm: 1,
    });
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

#[test]
fn shl_u64_imm_oversize() {
    let func = func_with_single_op(MicroOp::ShlU64Imm {
        dst: FO(0),
        src: FO(8),
        imm: 64,
    });
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(
        errors.iter().any(|e| e.message.contains("shift amount")),
        "expected oversize-shift error, got: {:?}",
        errors
    );
}

#[test]
fn shr_u64_imm_oversize() {
    let func = func_with_single_op(MicroOp::ShrU64Imm {
        dst: FO(0),
        src: FO(8),
        imm: 100,
    });
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(
        errors.iter().any(|e| e.message.contains("shift amount")),
        "expected oversize-shift error, got: {:?}",
        errors
    );
}

#[test]
fn shl_u64_imm_in_range_ok() {
    let func = func_with_single_op(MicroOp::ShlU64Imm {
        dst: FO(0),
        src: FO(8),
        imm: 63,
    });
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

// ---------------------------------------------------------------------------
// Multiple errors collected
// ---------------------------------------------------------------------------

#[test]
fn multiple_errors_collected() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            StoreImm8 {
                dst: FO(100),
                imm: 0u64.to_le_bytes(),
            }, // out of bounds
            Jump {
                target: CO(99),
                gas: 0,
            }, // invalid target
            Return,
        ]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(
        errors.len() >= 2,
        "expected at least 2 errors, got {}",
        errors.len()
    );
}

// ---------------------------------------------------------------------------
// Op/variant tightening
//
// Descriptor table self-soundness (reserved indices, nonzero sizes,
// in-bounds pointer offsets, etc.) is now enforced structurally by
// `ObjectDescriptorTable`; see its unit tests in `runtime/src/types.rs`.
// ---------------------------------------------------------------------------

fn vec_pushback_func(descriptor_id: DescriptorId) -> Function {
    use MicroOp::*;
    Function {
        code: Code::from_vec(vec![
            VecNew { dst: FO(0) },
            SlotBorrow {
                dst: FO(16),
                local: FO(0),
            },
            StoreImm8 {
                dst: FO(8),
                imm: 1u64.to_le_bytes(),
            },
            VecPushBack {
                vec_ref: FO(16),
                elem: FO(8),
                elem_size: 8,
                descriptor_id,
            },
            Return,
        ]),
        param_and_local_sizes_sum: 32,
        extended_frame_size: 56,
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    }
}

#[test]
fn vec_pushback_accepts_trivial_descriptor() {
    // A pointer-free vector canonically uses the Trivial descriptor.
    let func = vec_pushback_func(TRIVIAL_DESCRIPTOR_ID);
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

#[test]
fn vec_pushback_rejects_non_vector_descriptor() {
    // A Struct descriptor is neither Trivial nor a Vector.
    let mut descriptors = ObjectDescriptorTable::new();
    let struct_desc =
        descriptors.push(ObjectDescriptor::new_struct(8, PointerMap::empty()).unwrap());
    let func = vec_pushback_func(struct_desc);
    let errors = verify_function(&func, &DescriptorAndLayoutTables {
        descriptors,
        layouts: ValueLayoutTable::new(),
    });
    assert!(errors.iter().any(|e| e.message.contains("VecPushBack")
        && e.message.contains("not a non-empty Vector or Trivial")));
}

#[test]
fn heap_new_rejects_vector_descriptor() {
    use MicroOp::*;
    let func = Function {
        code: Code::from_vec(vec![
            HeapNew {
                dst: FO(0),
                descriptor_id: POINTER_VEC_DESCRIPTOR_ID,
            },
            Return,
        ]),
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    };
    let errors = verify_function(&func, &trivial_descriptors());
    assert!(errors
        .iter()
        .any(|e| e.message.contains("not a Struct or Enum")));
}

/// `HeapNew` must accept the descriptor with the layout table used to build it and
/// reject it when the nested three-pointer struct's layout is missing.
#[test]
fn heap_new_checks_the_descriptor_pointer_map() {
    use MicroOp::*;
    let mut layouts = ValueLayoutTable::new();
    let inner = push_captured_layout(&mut layouts, 24, &[
        (0, FUNCTION_LAYOUT_ID),
        (8, FUNCTION_LAYOUT_ID),
        (16, FUNCTION_LAYOUT_ID),
    ]);
    let outer = push_captured_layout(&mut layouts, 48, &[(0, inner), (24, inner)]);
    let pointers = PointerMap::of_value(&layouts, outer).unwrap();
    assert_eq!(pointers.nested().len(), 2);

    let mut descriptors = ObjectDescriptorTable::new();
    let descriptor_id = descriptors.push(ObjectDescriptor::new_struct(48, pointers).unwrap());
    let func = Function {
        code: Code::from_vec(vec![
            HeapNew {
                dst: FO(0),
                descriptor_id,
            },
            Return,
        ]),
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    };

    let tables = DescriptorAndLayoutTables {
        descriptors,
        layouts,
    };
    let errors = verify_function(&func, &tables);
    assert!(errors.is_empty(), "errors: {:?}", errors);

    let tables = DescriptorAndLayoutTables {
        descriptors: tables.descriptors,
        layouts: ValueLayoutTable::new(),
    };
    let errors = verify_function(&func, &tables);
    assert!(
        errors.iter().any(|error| error.message.contains("HeapNew")
            && error.message.contains("invalid pointer map")),
        "errors: {:?}",
        errors
    );
}

/// `CallClosure` operands must lie in the data region `[0, 16)`: metadata is
/// `[16, 40)` and the callee region `[40, 56)`.
#[test]
fn call_closure_operands_confined_to_data_region() {
    let errors_for = |closure_src: u32, arg_offset: u32| {
        let func = Function {
            code: Code::from_vec(vec![
                MicroOp::CallClosure(Box::new(CallClosureOp {
                    closure_src: FO(closure_src),
                    closure_ty: test_closure_ty(),
                    provided_args: vec![SizedSlot {
                        offset: FO(arg_offset),
                        size: 8,
                        align: 8,
                    }],
                })),
                MicroOp::Return,
            ]),
            param_and_local_sizes_sum: 16,
            extended_frame_size: 56,
            ..minimal_func()
        };
        verify_function(&func, &trivial_descriptors())
    };

    // Both operands together fill the data region exactly.
    let errors = errors_for(0, 8);
    assert!(errors.is_empty(), "{errors:?}");

    // Reject arguments that cross into metadata or lie in metadata or the
    // callee region, and a closure pointer in the callee region.
    for (closure_src, arg_offset) in [(0, 12), (0, 16), (0, 40), (40, 8)] {
        let errors = errors_for(closure_src, arg_offset);
        assert!(
            errors
                .iter()
                .any(|error| error.message.contains("outside the data region")),
            "closure_src {closure_src}, arg {arg_offset}: {errors:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// PackClosure captured layout
// ---------------------------------------------------------------------------

/// Publishes an anonymous struct layout, such as a closure's captured values,
/// of `size` bytes with one field per `(offset, id)`.
fn push_captured_layout(
    layouts: &mut ValueLayoutTable,
    size: u32,
    fields: &[(u32, LayoutId)],
) -> LayoutId {
    let fields = fields
        .iter()
        .map(|&(offset, id)| FieldValueLayout {
            offset,
            id,
            name: GlobalArenaPtr::from_static("f"),
        })
        .collect::<Vec<_>>();
    let layout = ValueLayout::struct_layout(
        &*layouts,
        None,
        size,
        8,
        None,
        LayoutFlags::empty(),
        fields.into_boxed_slice(),
    )
    .unwrap();
    layouts.push_anonymous(layout)
}

/// A `u64` capture from frame slot 0, then a `u8` capture from slot 8, packed
/// at offsets 0 and 8 of a 9-byte values region.
fn scalar_captures() -> Vec<SizedSlot> {
    vec![
        SizedSlot {
            offset: FO(0),
            size: 8,
            align: 8,
        },
        SizedSlot {
            offset: FO(8),
            size: 1,
            align: 1,
        },
    ]
}

/// A `PackClosure` of `captured` over an unresolved target, into slot 16.
fn pack_op(
    captured: Vec<SizedSlot>,
    captured_layout_id: Option<LayoutId>,
    descriptor_id: DescriptorId,
    values_size: u32,
) -> PackClosureOp {
    PackClosureOp {
        dst: FO(16),
        func_ref: ClosureFuncRef::Unresolved(test_func_ref()),
        mask: (1u64 << captured.len()) - 1,
        persistent: false,
        captured_data_descriptor_id: Some(descriptor_id),
        values_size,
        captured_layout_id,
        captured,
    }
}

/// A function that packs `op` and returns.
fn pack_closure_func(op: PackClosureOp) -> Function {
    Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[16]),
        ..func_with_single_op(MicroOp::PackClosure(Box::new(op)))
    }
}

/// Verifies a function packing `op` against `layouts` and the reserved
/// descriptors.
fn verify_pack(op: PackClosureOp, layouts: ValueLayoutTable) -> Vec<String> {
    let func = pack_closure_func(op);
    let provider = DescriptorAndLayoutTables {
        descriptors: ObjectDescriptorTable::new(),
        layouts,
    };
    verify_function(&func, &provider)
        .into_iter()
        .map(|e| e.message)
        .collect()
}

fn assert_error(errors: &[String], needle: &str) {
    assert!(
        errors.iter().any(|e| e.contains(needle)),
        "expected an error containing {needle:?}, got {errors:?}"
    );
}

#[test]
fn valid_pack_closure_with_captured_layout() {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 9, &[(0, U64_LAYOUT_ID), (8, U8_LAYOUT_ID)]);
    let errors = verify_pack(
        pack_op(scalar_captures(), Some(id), TRIVIAL_DESCRIPTOR_ID, 9),
        layouts,
    );
    assert!(errors.is_empty(), "errors: {:?}", errors);
}

#[test]
fn pack_closure_rejects_missing_captured_layout() {
    let errors = verify_pack(
        pack_op(scalar_captures(), None, TRIVIAL_DESCRIPTOR_ID, 9),
        ValueLayoutTable::new(),
    );
    assert_error(&errors, "does not match 2 captures");
}

#[test]
fn pack_closure_rejects_unknown_captured_layout() {
    let errors = verify_pack(
        pack_op(
            scalar_captures(),
            Some(LayoutId::from_usize(1000)),
            TRIVIAL_DESCRIPTOR_ID,
            9,
        ),
        ValueLayoutTable::new(),
    );
    assert_error(&errors, "unknown captured_layout_id");
}

#[test]
fn pack_closure_rejects_non_struct_captured_layout() {
    let errors = verify_pack(
        pack_op(
            scalar_captures(),
            Some(U64_LAYOUT_ID),
            TRIVIAL_DESCRIPTOR_ID,
            9,
        ),
        ValueLayoutTable::new(),
    );
    assert_error(&errors, "is not a struct layout");
}

#[test]
fn pack_closure_rejects_captured_layout_field_count() {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 9, &[(0, U64_LAYOUT_ID)]);
    let errors = verify_pack(
        pack_op(scalar_captures(), Some(id), TRIVIAL_DESCRIPTOR_ID, 9),
        layouts,
    );
    assert_error(&errors, "has 1 fields for 2 captures");
}

#[test]
fn pack_closure_rejects_captured_layout_size() {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 16, &[(0, U64_LAYOUT_ID), (8, U8_LAYOUT_ID)]);
    let errors = verify_pack(
        pack_op(scalar_captures(), Some(id), TRIVIAL_DESCRIPTOR_ID, 9),
        layouts,
    );
    assert_error(&errors, "captured layout size 16 != values_size 9");
}

#[test]
fn pack_closure_rejects_captured_layout_offset() {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 16, &[(0, U64_LAYOUT_ID), (12, U8_LAYOUT_ID)]);
    let errors = verify_pack(
        pack_op(scalar_captures(), Some(id), TRIVIAL_DESCRIPTOR_ID, 9),
        layouts,
    );
    assert_error(&errors, "field 1 at offset 12 != packed offset 8");
}

#[test]
fn pack_closure_rejects_captured_layout_field_size() {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 9, &[(0, U32_LAYOUT_ID), (8, U8_LAYOUT_ID)]);
    let errors = verify_pack(
        pack_op(scalar_captures(), Some(id), TRIVIAL_DESCRIPTOR_ID, 9),
        layouts,
    );
    assert_error(&errors, "field 0 is (4, 4) but captured[0] is (8, 8)");
}

#[test]
fn pack_closure_rejects_untraced_captured_pointer() {
    // A function value is a heap pointer, which the `Trivial` descriptor would
    // leave untraced.
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 8, &[(0, FUNCTION_LAYOUT_ID)]);
    let captured = vec![SizedSlot {
        offset: FO(0),
        size: 8,
        align: 8,
    }];
    let errors = verify_pack(
        pack_op(captured, Some(id), TRIVIAL_DESCRIPTOR_ID, 8),
        layouts,
    );
    assert_error(&errors, "captured layout pointer map");
    assert_error(&errors, "!= descriptor pointer map");
}

/// The same field layout ID denotes a `u64` wrapper during construction and a
/// function wrapper during verification. The capture map and `Trivial` descriptor
/// agree, but both omit the function pointer. `PackClosure` must detect the
/// mismatch with the field layout.
#[test]
fn pack_closure_rejects_a_captured_map_missing_a_field_pointer() {
    let mut built = ValueLayoutTable::new();
    let mut layouts = ValueLayoutTable::new();
    let child = push_captured_layout(&mut built, 8, &[(0, U64_LAYOUT_ID)]);
    assert_eq!(
        push_captured_layout(&mut layouts, 8, &[(0, FUNCTION_LAYOUT_ID)]),
        child
    );
    let field = FieldValueLayout {
        offset: 0,
        id: child,
        name: GlobalArenaPtr::from_static("f"),
    };
    let captured_layout = ValueLayout::struct_layout(
        &built,
        None,
        8,
        8,
        None,
        LayoutFlags::empty(),
        Box::new([field]),
    )
    .unwrap();
    let id = layouts.push_anonymous(captured_layout);
    let captured = vec![SizedSlot {
        offset: FO(0),
        size: 8,
        align: 8,
    }];
    let errors = verify_pack(
        pack_op(captured, Some(id), TRIVIAL_DESCRIPTOR_ID, 8),
        layouts,
    );
    assert_error(&errors, "has a pointer map that differs from its fields");
    assert!(
        !errors
            .iter()
            .any(|error| error.contains("!= descriptor pointer map")),
        "errors: {errors:?}"
    );
}

/// A callee with one parameter of type `ty` in an 8-byte slot, so only its
/// layout can disagree with a `u64` capture.
fn resolved_callee(ty: InternedType) -> FunctionPtr {
    FunctionPtr::new(Box::new(Function {
        param_slots: vec![SizedSlot {
            offset: FO(0),
            size: 8,
            align: 8,
        }],
        param_tys: vec![ty],
        param_region_size: 8,
        ..minimal_func()
    }))
}

/// Verifies packing a `u64` capture for `callee`.
fn verify_resolved_pack(callee: FunctionPtr) -> Vec<String> {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 8, &[(0, U64_LAYOUT_ID)]);
    let captured = vec![SizedSlot {
        offset: FO(0),
        size: 8,
        align: 8,
    }];
    let op = PackClosureOp {
        func_ref: ClosureFuncRef::Resolved(callee),
        ..pack_op(captured, Some(id), TRIVIAL_DESCRIPTOR_ID, 8)
    };
    verify_pack(op, layouts)
}

#[test]
fn pack_closure_checks_resolved_param_layout() {
    let callee = resolved_callee(U32_TY);
    assert_error(&verify_resolved_pack(callee), "the callee's parameter has");
    // SAFETY: nothing references the leaked callee any more.
    unsafe { callee.free_unchecked() };

    let callee = resolved_callee(U64_TY);
    let errors = verify_resolved_pack(callee);
    assert!(errors.is_empty(), "errors: {:?}", errors);
    // SAFETY: nothing references the leaked callee any more.
    unsafe { callee.free_unchecked() };
}

// ---------------------------------------------------------------------------
// Pointer maps with nested values
// ---------------------------------------------------------------------------

/// Publishes a 24-byte struct of three function pointers. Its 12 bytes of direct
/// offsets exceed the 8-byte threshold for inlining a child map.
fn three_pointer_tables() -> (DescriptorAndLayoutTables, LayoutId) {
    let mut layouts = ValueLayoutTable::new();
    let three = push_captured_layout(&mut layouts, 24, &[
        (0, FUNCTION_LAYOUT_ID),
        (8, FUNCTION_LAYOUT_ID),
        (16, FUNCTION_LAYOUT_ID),
    ]);
    let tables = DescriptorAndLayoutTables {
        descriptors: ObjectDescriptorTable::new(),
        layouts,
    };
    (tables, three)
}

/// The pointer map of the values `(offset, layout)`, in ascending order.
fn map_of_values(tables: &DescriptorAndLayoutTables, values: &[(u32, LayoutId)]) -> PointerMap {
    let mut builder = PointerMapBuilder::new(tables);
    for &(offset, id) in values {
        builder.push_value(offset, id).unwrap();
    }
    builder.finish()
}

/// A frame layout holding the values `(offset, layout)`.
fn frame_values(tables: &DescriptorAndLayoutTables, values: &[(u32, LayoutId)]) -> FrameLayoutInfo {
    FrameLayoutInfo::new(map_of_values(tables, values))
}

/// A function with 64 bytes of locals (metadata at `[64, 88)`) whose frame
/// map is `frame` and whose one safe point, at a `ForceGC`, is `safe_point`.
fn safe_point_func(frame: FrameLayoutInfo, safe_point: FrameLayoutInfo) -> Function {
    Function {
        code: Code::from_vec(vec![MicroOp::ForceGC, MicroOp::Return]),
        param_and_local_sizes_sum: 64,
        extended_frame_size: 88,
        zero_frame: true,
        frame_layout: frame,
        safe_point_layouts: SortedSafePointEntries::new(vec![SafePointEntry {
            code_offset: CO(0),
            layout: safe_point,
        }]),
        ..minimal_func()
    }
}

fn messages(func: &Function, tables: &DescriptorAndLayoutTables) -> Vec<String> {
    verify_function(func, tables)
        .into_iter()
        .map(|e| e.message)
        .collect()
}

/// A safe-point slot at 16 overlaps the frame's nested struct `[0, 24)`. A slot at
/// 24 is adjacent and valid.
#[test]
fn safe_point_slot_inside_a_frame_nested_value_is_rejected() {
    let (tables, three) = three_pointer_tables();
    let func = safe_point_func(frame_values(&tables, &[(0, three)]), pointer_slots(&[16]));
    assert_error(
        &messages(&func, &tables),
        "safe_point_layouts: traced [16, 24) overlaps frame_layout [0, 24)",
    );

    let func = safe_point_func(frame_values(&tables, &[(0, three)]), pointer_slots(&[24]));
    let errors = messages(&func, &tables);
    assert!(errors.is_empty(), "errors: {errors:?}");
}

/// The safe-point struct covers `[8, 32)`. Frame slots at 0 and 32 are disjoint
/// from it, while the slot at 24 overlaps.
#[test]
fn frame_slot_inside_a_safe_point_nested_value_is_rejected() {
    let (tables, three) = three_pointer_tables();
    let func = safe_point_func(pointer_slots(&[24]), frame_values(&tables, &[(8, three)]));
    assert_error(
        &messages(&func, &tables),
        "safe_point_layouts: traced [8, 32) overlaps frame_layout [24, 32)",
    );

    let func = safe_point_func(
        pointer_slots(&[0, 32]),
        frame_values(&tables, &[(8, three)]),
    );
    let errors = messages(&func, &tables);
    assert!(errors.is_empty(), "errors: {errors:?}");
}

/// Nested entries in the frame and safe-point maps may share a boundary in either
/// order. Their byte ranges must be disjoint.
#[test]
fn nested_values_touching_at_a_boundary_are_accepted() {
    let (tables, three) = three_pointer_tables();
    for (frame_offset, safe_point_offset) in [(0, 24), (24, 0)] {
        let func = safe_point_func(
            frame_values(&tables, &[(frame_offset, three)]),
            frame_values(&tables, &[(safe_point_offset, three)]),
        );
        let errors = messages(&func, &tables);
        assert!(errors.is_empty(), "errors: {errors:?}");
    }

    let func = safe_point_func(
        frame_values(&tables, &[(0, three)]),
        frame_values(&tables, &[(16, three)]),
    );
    assert_error(
        &messages(&func, &tables),
        "safe_point_layouts: traced [16, 40) overlaps frame_layout [0, 24)",
    );
}

/// A 24-byte nested entry at 40 ends at the metadata boundary. At 48 it overlaps
/// metadata. The same boundary applies to frame and safe-point entries.
#[test]
fn nested_value_reaching_into_metadata_is_rejected() {
    let (tables, three) = three_pointer_tables();
    let empty = FrameLayoutInfo::empty;
    for (frame, safe_point) in [
        (frame_values(&tables, &[(48, three)]), empty()),
        (empty(), frame_values(&tables, &[(48, three)])),
    ] {
        let func = safe_point_func(frame, safe_point);
        assert_error(
            &messages(&func, &tables),
            "access [48, 72) overlaps metadata [64, 88)",
        );
    }
    for (frame, safe_point) in [
        (frame_values(&tables, &[(40, three)]), empty()),
        (empty(), frame_values(&tables, &[(40, three)])),
    ] {
        let func = safe_point_func(frame, safe_point);
        let errors = messages(&func, &tables);
        assert!(errors.is_empty(), "errors: {errors:?}");
    }
}

/// Builds a native call whose argument offsets are relative to the native frame
/// starting at byte 32 of the caller.
fn native_call_func(args: &[(u32, u32)], pointers: PointerMap) -> Function {
    let args = args
        .iter()
        .map(|&(offset, size)| FrameSlot { offset, size })
        .collect::<Vec<_>>();
    let abi = NativeABI::new(args, vec![], pointers, vec![], vec![]).unwrap();
    let extended_frame_size = 32 + abi.total_frame_size() as usize;
    Function {
        code: Code::from_vec(vec![
            MicroOp::CallNative {
                native_idx: NativeIdx(0),
                ty_args: EMPTY_TYPE_LIST,
                abi: Box::new(abi),
            },
            MicroOp::Return,
        ]),
        extended_frame_size,
        ..minimal_func()
    }
}

/// The arguments cover `[0, 8)` and `[16, 24)`. A pointer slot at 8 falls in the
/// gap.
#[test]
fn native_map_slot_between_args_is_rejected() {
    let (tables, _) = three_pointer_tables();
    let args = [(0, 8), (16, 8)];
    let func = native_call_func(&args, PointerMap::from_slots(vec![8]).unwrap());
    assert_error(
        &messages(&func, &tables),
        "native ABI: pointer map traces [8, 16), which is not inside one arg",
    );

    let func = native_call_func(&args, PointerMap::from_slots(vec![0, 16]).unwrap());
    let errors = messages(&func, &tables);
    assert!(errors.is_empty(), "errors: {errors:?}");
}

/// A 24-byte nested entry fits in the second argument at offset 8. At offset 0 it
/// crosses the argument boundary.
#[test]
fn native_map_value_spanning_two_args_is_rejected() {
    let (tables, three) = three_pointer_tables();
    let args = [(0, 8), (8, 24)];
    let func = native_call_func(&args, map_of_values(&tables, &[(0, three)]));
    assert_error(
        &messages(&func, &tables),
        "native ABI: pointer map traces [0, 24), which is not inside one arg",
    );

    let func = native_call_func(&args, map_of_values(&tables, &[(8, three)]));
    let errors = messages(&func, &tables);
    assert!(errors.is_empty(), "errors: {errors:?}");
}

/// Both forms of `DeepCopyHeapPtrs` require an 8-byte-aligned base.
#[test]
fn deep_copy_with_a_misaligned_base_is_rejected() {
    let (tables, three) = three_pointer_tables();
    let func = |base: u32, pointers: OwnedPointers| Function {
        code: Code::from_vec(vec![
            MicroOp::DeepCopyHeapPtrs {
                base: FO(base),
                pointers,
            },
            MicroOp::Return,
        ]),
        param_and_local_sizes_sum: 40,
        extended_frame_size: 64,
        ..minimal_func()
    };
    let map = || OwnedPointers::Map(Box::new(map_of_values(&tables, &[(0, three)])));
    for pointers in [OwnedPointers::OneSlot(0), map()] {
        assert_error(
            &messages(&func(4, pointers), &tables),
            "DeepCopyHeapPtrs: base 4 is not 8-byte aligned",
        );
    }
    for pointers in [OwnedPointers::OneSlot(0), map()] {
        let errors = messages(&func(8, pointers), &tables);
        assert!(errors.is_empty(), "errors: {errors:?}");
    }
}

/// The caller initializes the parameter at 0. The local at 8 requires frame zeroing
/// before GC can safely trace it.
#[test]
fn traced_local_requires_zero_frame() {
    let func = |zero_frame: bool, offsets: &[u32]| Function {
        param_slots: vec![SizedSlot {
            offset: FO(0),
            size: 8,
            align: 8,
        }],
        param_tys: vec![U64_TY],
        param_region_size: 8,
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        zero_frame,
        frame_layout: pointer_slots(offsets),
        ..minimal_func()
    };
    let tables = trivial_descriptors();
    assert_error(
        &messages(&func(false, &[0, 8]), &tables),
        "frame_layout traces bytes up to 16 past the parameters ending at 8, but zero_frame is false",
    );
    for func in [func(true, &[0, 8]), func(false, &[0])] {
        let errors = messages(&func, &tables);
        assert!(errors.is_empty(), "errors: {errors:?}");
    }
}

/// A 16-byte parameter region with one 8-byte parameter leaves slot 8 uninitialized
/// even with frame zeroing. Ending the region at 8 includes that slot in the zeroed
/// locals.
#[test]
fn param_region_must_end_with_the_parameters() {
    let func = |param_region_size: usize| Function {
        param_slots: vec![SizedSlot {
            offset: FO(0),
            size: 8,
            align: 8,
        }],
        param_tys: vec![U64_TY],
        param_region_size,
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        zero_frame: true,
        frame_layout: pointer_slots(&[8]),
        ..minimal_func()
    };
    let tables = trivial_descriptors();
    assert_error(
        &messages(&func(16), &tables),
        "param_region_size (16) must equal the end of the parameter slots (8)",
    );
    let errors = messages(&func(8), &tables);
    assert!(errors.is_empty(), "errors: {errors:?}");
}
