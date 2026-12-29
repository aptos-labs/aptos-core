// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Tests for the well-formedness checker (`check_function_well_formedness`).

use mono_move_alloc::GlobalArenaPtr;
use mono_move_core::{
    check_function_well_formedness,
    interner::{FunctionRef, InternedFunctionRef, ModuleId},
    native::{FrameSlot, NativeABI, NativeIdx},
    types::{
        InternedType, InternedTypeList, Type, ADDRESS_TY, EMPTY_TYPE_LIST, U32_TY, U64_TY, U8_TY,
    },
    value_layout::{FUNCTION_LAYOUT_ID, U32_LAYOUT_ID, U64_LAYOUT_ID, U8_LAYOUT_ID},
    BcsSize, CallClosureOp, ClosureFuncRef, Code, CodeOffset as CO, ConstantPoolIndex,
    DescriptorId, DescriptorProvider, FieldValueLayout, FrameLayoutInfo, FrameOffset as FO,
    Function, FunctionDefinitionIndex, FunctionPtr, IntBinaryOp, IntNegateOp, IntOperand,
    IntShiftOp, IntTy, JumpValueCmpOp, JumpValueRefCmpOp, LayoutFlags, LayoutId, LayoutProvider,
    MicroOp, ObjectDescriptor, ObjectDescriptorTable, OwnedPointers, PackClosureOp, PointerMap,
    PointerMapBuilder, SafePointEntry, ShiftOperand, SizedSlot, SortedSafePointEntries, ValueCmpOp,
    ValueLayout, ValueLayoutTable, ValueRefCmpOp, VecUnpackOp, POINTER_VEC_DESCRIPTOR_ID,
    TRIVIAL_DESCRIPTOR_ID,
};
use move_core_types::{ability::AbilitySet, function::ClosureMask};
use std::sync::LazyLock;

/// Published layouts and descriptors, including the reserved primitive layouts.
struct TestProvider {
    descriptors: ObjectDescriptorTable,
    layouts: ValueLayoutTable,
}

impl TestProvider {
    fn new(descriptors: ObjectDescriptorTable) -> Self {
        Self {
            descriptors,
            layouts: standard_layouts().0,
        }
    }
}

/// Publishes an anonymous `size`-byte struct with one field per `(offset, id)`.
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
        BcsSize::AtLeast(0),
        LayoutFlags::empty(),
        fields.into_boxed_slice(),
    )
    .unwrap();
    layouts.push_anonymous(layout)
}

/// The layouts every [`TestProvider`] starts with, and the ids of its two
/// captured-values layouts: one `u64`, and `u8, u64, u8`.
fn standard_layouts() -> (ValueLayoutTable, LayoutId, LayoutId) {
    let mut layouts = ValueLayoutTable::new();
    let one_u64 = push_captured_layout(&mut layouts, 8, &[(0, U64_LAYOUT_ID)]);
    let u8_u64_u8 = push_captured_layout(&mut layouts, 17, &[
        (0, U8_LAYOUT_ID),
        (8, U64_LAYOUT_ID),
        (16, U8_LAYOUT_ID),
    ]);
    (layouts, one_u64, u8_u64_u8)
}

/// The constant pool of a function that has no `StoreImmVec`.
const NO_CONSTANTS: &[InternedType] = &[];

impl DescriptorProvider for TestProvider {
    fn descriptor(&self, id: DescriptorId) -> Option<&ObjectDescriptor> {
        self.descriptors.descriptor(id)
    }
}

impl LayoutProvider for TestProvider {
    fn layout(&self, id: LayoutId) -> Option<&ValueLayout> {
        self.layouts.layout(id)
    }

    fn layout_id(&self, ty: InternedType) -> Option<LayoutId> {
        self.layouts.layout_id(ty)
    }
}

/// A table holding only the reserved descriptors.
fn trivial_descriptors() -> TestProvider {
    TestProvider::new(ObjectDescriptorTable::new())
}

/// Module id for hand-built test functions.
static MODULE_ID: ModuleId = ModuleId::new(
    move_core_types::account_address::AccountAddress::ONE,
    GlobalArenaPtr::from_static("test"),
);

/// Interned function reference for hand-built test functions.
fn test_func_ref() -> InternedFunctionRef {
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

/// A frame layout with an 8-byte pointer slot at each listed offset.
fn pointer_slots(offsets: &[u32]) -> FrameLayoutInfo {
    FrameLayoutInfo::new(PointerMap::from_slots(offsets.to_vec()).unwrap())
}

/// A minimal well-formed function: one `Return`, param_and_local_sizes_sum 8.
fn minimal_func() -> Function {
    Function {
        func_ref: test_func_ref(),
        has_module_lock: false,
        is_persistent: false,
        def_idx: FunctionDefinitionIndex(0),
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
    assert_accepted(&func);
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
    assert_accepted(&func);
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
    assert_accepted(&func);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
    assert!(errors
        .iter()
        .any(|error| error.message.contains("number of origins")));

    // A table with one entry per micro-op passes.
    func.code = Code::with_origins(vec![MicroOp::Return], vec![0]);
    assert_accepted(&func);
}

// ---------------------------------------------------------------------------
// Pointer slots validation
// ---------------------------------------------------------------------------

#[test]
fn pointer_slots_offset_out_of_bounds() {
    let func = Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[104]), // The slot is outside the 32-byte frame.
        ..minimal_func()
    };
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("8-byte aligned")));
}

#[test]
fn args_size_exceeds_data_size() {
    let func = Function {
        param_region_size: 16, // > param_and_local_sizes_sum 8
        ..minimal_func()
    };
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
    assert!(!errors.is_empty());
    assert!(errors.iter().any(|e| e.message.contains("frame_size")));
}

// ---------------------------------------------------------------------------
// Static arithmetic constraints (imm-form ops)
// ---------------------------------------------------------------------------
//
// Unchecked u64 division, remainder, and shift ops require nonzero divisors
// and shift amounts below 64. The checker rejects violations of these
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    assert_accepted(&func);
}

#[test]
fn shl_u64_imm_oversize() {
    let func = func_with_single_op(MicroOp::ShlU64Imm {
        dst: FO(0),
        src: FO(8),
        imm: 64,
    });
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    assert_accepted(&func);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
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
    assert_accepted(&func);
}

#[test]
fn vec_pushback_rejects_non_vector_descriptor() {
    // A Struct descriptor is neither Trivial nor a Vector.
    let mut descriptors = ObjectDescriptorTable::new();
    let struct_desc =
        descriptors.push(ObjectDescriptor::new_struct(8, PointerMap::empty()).unwrap());
    let func = vec_pushback_func(struct_desc);
    let errors =
        check_function_well_formedness(&func, &TestProvider::new(descriptors), NO_CONSTANTS);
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
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
    assert!(errors
        .iter()
        .any(|e| e.message.contains("not a Struct or Enum")));
}

/// The `HeapNew` descriptor refers to a nested struct with three pointers.
/// The checker accepts it with the original layout table and rejects it when
/// the nested layout is missing.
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

    let tables = TestProvider {
        descriptors,
        layouts,
    };
    let errors = check_function_well_formedness(&func, &tables, NO_CONSTANTS);
    assert!(errors.is_empty(), "errors: {:?}", errors);

    let tables = TestProvider {
        descriptors: tables.descriptors,
        layouts: ValueLayoutTable::new(),
    };
    let errors = check_function_well_formedness(&func, &tables, NO_CONSTANTS);
    assert!(
        errors.iter().any(|error| error.message.contains("HeapNew")
            && error.message.contains("invalid pointer map")),
        "errors: {:?}",
        errors
    );
}

// ---------------------------------------------------------------------------
// Helpers for the checks below
// ---------------------------------------------------------------------------

fn slot(offset: u32, size: u32, align: u32) -> SizedSlot {
    SizedSlot {
        offset: FO(offset),
        size,
        align,
    }
}

/// `[T]` type list with a single `u64`.
fn one_u64() -> InternedTypeList {
    static LIST: [InternedType; 1] = [U64_TY];
    let list: &'static [InternedType] = &LIST;
    InternedTypeList::new(GlobalArenaPtr::from_static(list))
}

/// `[T]` type list with two `u64`s.
fn two_u64() -> InternedTypeList {
    static LIST: [InternedType; 2] = [U64_TY, U64_TY];
    let list: &'static [InternedType] = &LIST;
    InternedTypeList::new(GlobalArenaPtr::from_static(list))
}

fn ref_u64() -> InternedType {
    static REF: Type = Type::ImmutRef { inner: U64_TY };
    GlobalArenaPtr::from_static(&REF)
}

fn errors_of(func: &Function) -> Vec<String> {
    check_function_well_formedness(func, &trivial_descriptors(), NO_CONSTANTS)
        .into_iter()
        .map(|e| e.message)
        .collect()
}

fn assert_error_contains(func: &Function, needle: &str) {
    let errors = errors_of(func);
    assert!(
        errors.iter().any(|m| m.contains(needle)),
        "expected an error containing {needle:?}, got {errors:#?}"
    );
}

fn assert_accepted(func: &Function) {
    let errors = errors_of(func);
    assert!(errors.is_empty(), "unexpected errors: {errors:#?}");
}

/// A callee with one `u64` parameter at offset 0 and no return values.
fn one_param_callee() -> Function {
    Function {
        param_slots: vec![slot(0, 8, 8)],
        param_tys: vec![U64_TY],
        param_region_size: 8,
        ..minimal_func()
    }
}

// ---------------------------------------------------------------------------
// Alignment
// ---------------------------------------------------------------------------

#[test]
fn misaligned_u64_slot_rejected() {
    let func = func_with_single_op(MicroOp::AddU64 {
        dst: FO(4),
        lhs: FO(8),
        rhs: FO(8),
    });
    assert_error_contains(&func, "not 8-byte aligned");
}

#[test]
fn misaligned_fat_pointer_rejected() {
    let func = func_with_single_op(MicroOp::VecLen {
        dst: FO(0),
        vec_ref: FO(4),
    });
    assert_error_contains(&func, "[4, 20) is not 8-byte aligned");
}

#[test]
fn move8_and_byte_copies_need_no_alignment() {
    assert_accepted(&func_with_single_op(MicroOp::Move8 {
        dst: FO(1),
        src: FO(9),
    }));
    assert_accepted(&func_with_single_op(MicroOp::Move {
        dst: FO(1),
        src: FO(9),
        size: 8,
    }));
    // The frame side of the 8-byte heap moves is unaligned too.
    assert_accepted(&func_with_single_op(MicroOp::HeapMoveFrom8 {
        dst: FO(1),
        heap_ptr: FO(16),
        offset: 0,
    }));
}

#[test]
fn int_slots_use_natural_alignment_up_to_max_align() {
    // u32 operands must be 4-aligned.
    let func = func_with_single_op(MicroOp::IntAdd(IntBinaryOp {
        dst: FO(2),
        lhs: FO(0),
        rhs: IntOperand::SlotU32(FO(4)),
    }));
    assert_error_contains(&func, "[2, 6) is not 4-byte aligned");
    // u128 slots are 8-aligned under the layout convention, even though the
    // interpreter happens to read them unaligned.
    let func = func_with_single_op(MicroOp::IntAdd(IntBinaryOp {
        dst: FO(4),
        lhs: FO(4),
        rhs: IntOperand::SlotU128(FO(4)),
    }));
    assert_error_contains(&func, "[4, 20) is not 8-byte aligned");
    assert_accepted(&func_with_single_op(MicroOp::IntAdd(IntBinaryOp {
        dst: FO(8),
        lhs: FO(8),
        rhs: IntOperand::SlotU128(FO(8)),
    })));
}

#[test]
fn value_cmp_uses_the_layout_alignment() {
    // A vector compares through an aligned 8-byte pointer.
    static VEC_U64: Type = Type::Vector { elem: U64_TY };
    let vec_ty: InternedType = GlobalArenaPtr::from_static(&VEC_U64);
    let func = func_with_single_op(MicroOp::ValueCmp(ValueCmpOp {
        negate: false,
        dst: FO(0),
        lhs: FO(4),
        rhs: FO(16),
        ty: vec_ty,
    }));
    let mut provider = trivial_descriptors();
    let elem_id = provider.layout_id(U64_TY).unwrap();
    provider
        .layouts
        .push(ValueLayout::vector(vec_ty, elem_id, TRIVIAL_DESCRIPTOR_ID));
    let errors = check_function_well_formedness(&func, &provider, NO_CONSTANTS);
    assert!(
        errors
            .iter()
            .any(|e| e.message.contains("[4, 12) is not 8-byte aligned")),
        "{errors:#?}"
    );
}

// ---------------------------------------------------------------------------
// Frame geometry, parameter and return slots
// ---------------------------------------------------------------------------

#[test]
fn callee_fp_must_be_aligned() {
    // `param_and_local_sizes_sum` is 8-aligned, but `frame_size()` is what
    // the callee fp lands on; with FRAME_METADATA_SIZE = 24 the two agree,
    // so only the first message fires for a misaligned sum.
    let func = Function {
        param_and_local_sizes_sum: 12,
        extended_frame_size: 48,
        ..minimal_func()
    };
    assert_error_contains(
        &func,
        "param_and_local_sizes_sum (12) must be 8-byte aligned",
    );
    assert_error_contains(&func, "frame_size() (36) must be 8-byte aligned");
}

#[test]
fn param_slot_count_must_match_param_types() {
    let func = Function {
        param_slots: vec![slot(0, 8, 8)],
        param_tys: vec![],
        param_region_size: 8,
        ..minimal_func()
    };
    assert_error_contains(
        &func,
        "number of param slots (1) must equal number of param types (0)",
    );
}

#[test]
fn param_slot_must_lie_in_param_region() {
    let func = Function {
        param_region_size: 0,
        ..one_param_callee()
    };
    assert_error_contains(&func, "param slot [0, 8) exceeds param_region_size (0)");
    assert_accepted(&one_param_callee());
}

#[test]
fn param_slots_must_be_ascending_and_disjoint() {
    let func = Function {
        param_slots: vec![slot(0, 8, 8), slot(4, 8, 4)],
        param_tys: vec![U64_TY, U64_TY],
        param_region_size: 16,
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        ..minimal_func()
    };
    assert_error_contains(&func, "param slot 1: offset 4 != packed offset 8");
}

#[test]
fn sized_slot_alignment_is_validated() {
    let bad_align = Function {
        param_slots: vec![slot(0, 8, 0)],
        ..one_param_callee()
    };
    assert_error_contains(
        &bad_align,
        "param slot 0: align 0 must be a power of two in [1, 8]",
    );
    let too_big = Function {
        param_slots: vec![slot(0, 8, 16)],
        ..one_param_callee()
    };
    assert_error_contains(&too_big, "align 16 must be a power of two in [1, 8]");
    let misaligned = Function {
        param_slots: vec![slot(4, 8, 8)],
        param_region_size: 16,
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        ..one_param_callee()
    };
    assert_error_contains(&misaligned, "param slot 0: offset 4 is not 8-byte aligned");
    let zero_size = Function {
        param_slots: vec![slot(0, 0, 8)],
        ..one_param_callee()
    };
    assert_error_contains(&zero_size, "param slot 0: size must be > 0");
}

#[test]
fn return_slot_count_must_match_return_types() {
    let func = Function {
        return_slots: vec![slot(0, 8, 8)],
        return_tys: EMPTY_TYPE_LIST,
        ..minimal_func()
    };
    assert_error_contains(
        &func,
        "number of return slots (1) must equal number of return types (0)",
    );
}

#[test]
fn return_slots_must_fit_data_region_and_be_disjoint() {
    let too_wide = Function {
        return_slots: vec![slot(0, 16, 8)],
        return_tys: one_u64(),
        ..minimal_func()
    };
    assert_error_contains(
        &too_wide,
        "return slot [0, 16) exceeds param_and_local_sizes_sum (8)",
    );
    let overlapping = Function {
        return_slots: vec![slot(0, 8, 8), slot(0, 8, 8)],
        return_tys: two_u64(),
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        ..minimal_func()
    };
    assert_error_contains(&overlapping, "return slot 1: offset 0 != packed offset 8");
}

// ---------------------------------------------------------------------------
// GC layouts
// ---------------------------------------------------------------------------

#[test]
fn pointer_slot_beyond_params_requires_zero_frame() {
    let func = Function {
        zero_frame: false,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    };
    assert_error_contains(
        &func,
        "frame_layout traces [0, 8) beyond param_region_size (0) but zero_frame is false",
    );
    assert_accepted(&Function {
        zero_frame: true,
        ..func
    });
    // A pointer-typed parameter is written by the caller and needs no zeroing.
    assert_accepted(&Function {
        zero_frame: false,
        frame_layout: pointer_slots(&[0]),
        ..one_param_callee()
    });
}

#[test]
fn safe_points_must_be_sorted_in_bounds_at_allocating_ops_and_disjoint_from_base() {
    let safe_point = |co: u32, offsets: &[u32]| SafePointEntry {
        code_offset: CO(co),
        layout: pointer_slots(offsets),
    };
    // `ForceGC` is allocating; `Return` is not.
    let base = || Function {
        code: Code::from_vec(vec![MicroOp::ForceGC, MicroOp::Return]),
        param_and_local_sizes_sum: 24,
        extended_frame_size: 48,
        ..minimal_func()
    };
    let unsorted = Function {
        safe_point_layouts: SortedSafePointEntries::new(vec![
            safe_point(1, &[]),
            safe_point(0, &[]),
        ]),
        ..base()
    };
    assert_error_contains(&unsorted, "entries not strictly sorted");
    let out_of_bounds = Function {
        safe_point_layouts: SortedSafePointEntries::new(vec![safe_point(5, &[])]),
        ..base()
    };
    assert_error_contains(&out_of_bounds, "code_offset 5 out of bounds");
    let not_allocating = Function {
        safe_point_layouts: SortedSafePointEntries::new(vec![safe_point(1, &[0])]),
        ..base()
    };
    assert_error_contains(&not_allocating, "is not at an allocating op");
    let duplicate = Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        safe_point_layouts: SortedSafePointEntries::new(vec![safe_point(0, &[0])]),
        ..base()
    };
    assert_error_contains(
        &duplicate,
        "safe_point_layouts: traced [0, 8) overlaps frame_layout [0, 8)",
    );
    let ok = Function {
        safe_point_layouts: SortedSafePointEntries::new(vec![safe_point(0, &[8])]),
        ..base()
    };
    assert_accepted(&ok);
}

// ---------------------------------------------------------------------------
// Control flow
// ---------------------------------------------------------------------------

#[test]
fn last_op_must_not_fall_through() {
    let falls_off = Function {
        code: Code::from_vec(vec![MicroOp::StoreImm8 {
            dst: FO(0),
            imm: [0; 8],
        }]),
        ..minimal_func()
    };
    assert_error_contains(&falls_off, "last op must not fall through");
    for terminator in [
        MicroOp::Return,
        MicroOp::Abort { code: FO(0) },
        MicroOp::Jump {
            target: CO(0),
            gas: 0,
        },
    ] {
        assert_accepted(&Function {
            code: Code::from_vec(vec![terminator]),
            ..minimal_func()
        });
    }
}

// ---------------------------------------------------------------------------
// Statically decidable runtime invariant violations
// ---------------------------------------------------------------------------

#[test]
fn scalar_operands_must_not_alias_pointer_slots() {
    let with_ptr_slot = |op| Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..func_with_single_op(op)
    };
    // A u64 op on the pointer slot itself.
    assert_error_contains(
        &with_ptr_slot(MicroOp::AddU64 {
            dst: FO(0),
            lhs: FO(8),
            rhs: FO(8),
        }),
        "access [0, 8) aliases frame_layout pointer slot 0",
    );
    // A u32 op straddling the pointer slot's tail.
    assert_error_contains(
        &with_ptr_slot(MicroOp::IntAdd(IntBinaryOp {
            dst: FO(4),
            lhs: FO(8),
            rhs: IntOperand::SlotU32(FO(8)),
        })),
        "access [4, 8) aliases frame_layout pointer slot 0",
    );
    // Byte copies and pointer kinds may touch it.
    assert_accepted(&with_ptr_slot(MicroOp::Move8 {
        dst: FO(0),
        src: FO(8),
    }));
    assert_accepted(&with_ptr_slot(MicroOp::VecNew { dst: FO(0) }));
    // A scalar next to the slot is fine.
    assert_accepted(&with_ptr_slot(MicroOp::StoreRandomU64 { dst: FO(8) }));
}

#[test]
fn scalar_operands_must_not_alias_safe_point_pointer_slots() {
    // `MoveFrom` allocates, so it may carry a safe point; its 32-byte `addr`
    // operand at 0 overlaps a pointer slot listed at 8.
    let func = Function {
        code: Code::from_vec(vec![
            MicroOp::MoveFrom {
                dst: FO(32),
                addr: FO(0),
                ty: U64_TY,
            },
            MicroOp::Return,
        ]),
        param_and_local_sizes_sum: 40,
        extended_frame_size: 64,
        safe_point_layouts: SortedSafePointEntries::new(vec![SafePointEntry {
            code_offset: CO(0),
            layout: pointer_slots(&[8]),
        }]),
        ..minimal_func()
    };
    assert_error_contains(&func, "access [0, 32) aliases safe-point pointer slot 8");
}

#[test]
fn bitwise_on_signed_rejected() {
    let func = func_with_single_op(MicroOp::IntBitAnd(IntBinaryOp {
        dst: FO(0),
        lhs: FO(0),
        rhs: IntOperand::SlotI64(FO(8)),
    }));
    assert_error_contains(&func, "bitwise on signed type");
}

#[test]
fn shift_on_signed_rejected() {
    let func = func_with_single_op(MicroOp::IntShl(IntShiftOp {
        ty: IntTy::I64,
        dst: FO(0),
        lhs: FO(0),
        rhs: ShiftOperand::ImmU8(1),
    }));
    assert_error_contains(&func, "shift on signed type");
    assert_accepted(&func_with_single_op(MicroOp::IntShl(IntShiftOp {
        ty: IntTy::U64,
        dst: FO(0),
        lhs: FO(0),
        rhs: ShiftOperand::SlotU8(FO(8)),
    })));
}

#[test]
fn negate_on_unsigned_rejected() {
    let func = func_with_single_op(MicroOp::IntNegate(IntNegateOp {
        ty: IntTy::U64,
        dst: FO(0),
        src: FO(0),
    }));
    assert_error_contains(&func, "negate on unsigned type");
    assert_accepted(&func_with_single_op(MicroOp::IntNegate(IntNegateOp {
        ty: IntTy::I64,
        dst: FO(0),
        src: FO(0),
    })));
}

#[test]
fn value_cmp_on_reference_type_rejected() {
    let func = func_with_single_op(MicroOp::ValueCmp(ValueCmpOp {
        negate: false,
        dst: FO(0),
        lhs: FO(0),
        rhs: FO(8),
        ty: ref_u64(),
    }));
    assert_error_contains(&func, "value comparison on a reference type");
}

// ---------------------------------------------------------------------------
// Offsets, sizes, and multi-destination ops
// ---------------------------------------------------------------------------

#[test]
fn heap_offset_plus_size_must_not_overflow() {
    assert_error_contains(
        &func_with_single_op(MicroOp::HeapReadOffset {
            dst: FO(0),
            obj_ref: FO(8),
            offset: u32::MAX,
            size: 1,
        }),
        "overflows u32",
    );
    assert_error_contains(
        &func_with_single_op(MicroOp::HeapMoveFrom {
            dst: FO(0),
            heap_ptr: FO(8),
            offset: u32::MAX,
            size: 8,
        }),
        "overflows u32",
    );
    assert_error_contains(
        &func_with_single_op(MicroOp::HeapMoveToImm8 {
            heap_ptr: FO(8),
            offset: u32::MAX - 4,
            imm: 0,
        }),
        "overflows u32",
    );
    assert_error_contains(
        &func_with_single_op(MicroOp::EnumReadVariantFieldByTag {
            dst: FO(0),
            enum_ref: FO(8),
            offsets: Box::new([None, Some(u32::MAX)]),
            size: 4,
        }),
        "overflows u32",
    );
}

/// Describes a value with an owned 8-byte pointer at each listed offset.
fn owned_slots(offsets: &[u32]) -> OwnedPointers {
    OwnedPointers::from_map(PointerMap::from_slots(offsets.to_vec()).unwrap())
}

#[test]
fn deep_copy_heap_ptrs_offsets_are_checked() {
    assert_error_contains(
        &func_with_single_op(MicroOp::DeepCopyHeapPtrs {
            base: FO(u32::MAX),
            pointers: OwnedPointers::OneSlot(1),
        }),
        "overflows u32",
    );
    assert_error_contains(
        &func_with_single_op(MicroOp::DeepCopyHeapPtrs {
            base: FO(0),
            pointers: OwnedPointers::OneSlot(4),
        }),
        "[4, 12) is not 8-byte aligned",
    );
    assert_accepted(&func_with_single_op(MicroOp::DeepCopyHeapPtrs {
        base: FO(0),
        pointers: owned_slots(&[0, 8]),
    }));
}

#[test]
fn vec_unpack_destinations_must_be_disjoint() {
    let func = func_with_single_op(MicroOp::VecUnpack(Box::new(VecUnpackOp {
        src: FO(16),
        elem_size: 8,
        dsts: vec![FO(0), FO(4)],
    })));
    assert_error_contains(&func, "destinations [0, 8) and [4, 12) overlap");
    assert_accepted(&func_with_single_op(MicroOp::VecUnpack(Box::new(
        VecUnpackOp {
            src: FO(16),
            elem_size: 8,
            dsts: vec![FO(8), FO(0)],
        },
    ))));
}

#[test]
fn slot_borrow_base_must_be_in_data_region() {
    let func = func_with_single_op(MicroOp::SlotBorrow {
        dst: FO(0),
        local: FO(24),
    });
    assert_error_contains(
        &func,
        "SlotBorrow local 24 is outside the data region [0, 24)",
    );
}

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

#[test]
fn store_imm_vec_constant_index_must_exist() {
    let func = func_with_single_op(MicroOp::StoreImmVec {
        dst: FO(0),
        idx: ConstantPoolIndex(0),
    });
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), NO_CONSTANTS);
    assert!(errors
        .iter()
        .any(|e| e.message.contains("constant pool index 0 out of range")));
}

#[test]
fn store_imm_vec_destination_is_sized_for_the_constant() {
    let func = func_with_single_op(MicroOp::StoreImmVec {
        dst: FO(0),
        idx: ConstantPoolIndex(0),
    });
    // A u64 constant fits an 8-byte slot...
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), &[U64_TY][..]);
    assert!(errors.is_empty(), "{errors:#?}");
    // ...but a 32-byte address written at offset 0 runs into the metadata.
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), &[ADDRESS_TY][..]);
    assert!(errors
        .iter()
        .any(|e| e.message.contains("[0, 32) overlaps metadata")));
}

// ---------------------------------------------------------------------------
// Descriptors
// ---------------------------------------------------------------------------

#[test]
fn enum_new_tag_must_name_a_variant() {
    let mut descriptors = ObjectDescriptorTable::new();
    let enum_desc =
        descriptors.push(ObjectDescriptor::new_enum(16, vec![PointerMap::empty()]).unwrap());
    let struct_desc =
        descriptors.push(ObjectDescriptor::new_struct(8, PointerMap::empty()).unwrap());
    let provider = TestProvider::new(descriptors);
    let enum_new = |descriptor_id, variant| {
        func_with_single_op(MicroOp::EnumNew {
            dst: FO(0),
            descriptor_id,
            variant,
        })
    };
    let errors = check_function_well_formedness(&enum_new(enum_desc, 1), &provider, NO_CONSTANTS);
    assert!(errors
        .iter()
        .any(|e| e.message.contains("tag 1 out of range")));
    let errors = check_function_well_formedness(&enum_new(struct_desc, 0), &provider, NO_CONSTANTS);
    assert!(errors.iter().any(|e| e.message.contains("is not an Enum")));
    let errors = check_function_well_formedness(&enum_new(enum_desc, 0), &provider, NO_CONSTANTS);
    assert!(errors.is_empty(), "{errors:#?}");
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

fn native_call(abi: NativeABI) -> MicroOp {
    MicroOp::CallNative {
        native_idx: NativeIdx(0),
        ty_args: EMPTY_TYPE_LIST,
        abi: Box::new(abi),
    }
}

fn native_abi(args: Vec<FrameSlot>, offsets: &[u32]) -> NativeABI {
    let pointers = PointerMap::from_slots(offsets.to_vec()).unwrap();
    NativeABI::new(args, vec![], pointers, vec![], vec![]).unwrap()
}

#[test]
fn native_slot_region_must_fit_the_frame() {
    let abi = native_abi(vec![FrameSlot { offset: 0, size: 8 }], &[]);
    // frame_size() is 48 here, so the native's 8-byte region ends at 56.
    assert_error_contains(
        &func_with_single_op(native_call(abi.clone())),
        "native slot region [48, 56) exceeds extended_frame_size 48",
    );
    assert_accepted(&Function {
        extended_frame_size: 56,
        ..func_with_single_op(native_call(abi))
    });
}

#[test]
fn native_pointer_slots_must_lie_inside_args() {
    let with_abi = |abi| Function {
        extended_frame_size: 72,
        ..func_with_single_op(native_call(abi))
    };
    let two_args = || {
        vec![FrameSlot { offset: 0, size: 8 }, FrameSlot {
            offset: 16,
            size: 8,
        }]
    };
    // The slot at 8 falls in the gap between the arguments.
    assert_error_contains(
        &with_abi(native_abi(two_args(), &[8])),
        "native ABI: pointer map traces [8, 16), which is not inside one arg",
    );
    assert_accepted(&with_abi(native_abi(two_args(), &[0, 16])));
    let one_arg = vec![FrameSlot {
        offset: 0,
        size: 16,
    }];
    assert_accepted(&with_abi(native_abi(one_arg, &[0, 8])));
}

#[test]
fn native_required_descriptors_must_exist() {
    // Mint an id the trivial table does not hold.
    let mut other = ObjectDescriptorTable::new();
    let missing = other.push(ObjectDescriptor::new_struct(8, PointerMap::empty()).unwrap());
    let abi = NativeABI::new(vec![], vec![], PointerMap::empty(), vec![missing], vec![]).unwrap();
    assert_error_contains(
        &func_with_single_op(native_call(abi)),
        "native required descriptor 0",
    );
}

#[test]
fn call_direct_callee_must_fit_the_callee_region() {
    let callee = FunctionPtr::new(Box::new(Function {
        return_slots: vec![slot(0, 8, 8)],
        return_tys: one_u64(),
        ..one_param_callee()
    }));
    let call = MicroOp::CallByPtr { ptr: callee };
    // No callee region at all: frame_size() == extended_frame_size.
    assert_error_contains(
        &func_with_single_op(call.clone()),
        "CallByPtr: callee param_region_size 8 exceeds the callee region (0)",
    );
    assert_error_contains(
        &func_with_single_op(call.clone()),
        "CallByPtr: callee return slot 0 [0, 8) exceeds the callee region (0)",
    );
    assert_accepted(&Function {
        extended_frame_size: 56,
        ..func_with_single_op(call)
    });
    // SAFETY: every op holding the pointer has been dropped.
    unsafe { callee.free_unchecked() };
}

// ---------------------------------------------------------------------------
// Closures
// ---------------------------------------------------------------------------

fn pack_closure(op: PackClosureOp) -> Function {
    Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..func_with_single_op(MicroOp::PackClosure(Box::new(op)))
    }
}

/// One `one_param_callee` shared by every test that packs a closure. It is
/// never freed, and stays reachable from this static.
fn shared_one_param_callee() -> FunctionPtr {
    static CALLEE: LazyLock<FunctionPtr> =
        LazyLock::new(|| FunctionPtr::new(Box::new(one_param_callee())));
    *CALLEE
}

/// A closure over `one_param_callee` capturing its single `u64` parameter
/// from frame slot 8.
fn capturing_closure() -> PackClosureOp {
    PackClosureOp {
        dst: FO(0),
        func_ref: ClosureFuncRef::Resolved(shared_one_param_callee()),
        mask: ClosureMask::new(0b1),
        persistent: false,
        captured_data_descriptor_id: Some(TRIVIAL_DESCRIPTOR_ID),
        values_size: 8,
        captured_layout_id: Some(standard_layouts().1),
        captured: vec![slot(8, 8, 8)],
    }
}

#[test]
fn pack_closure_well_formed_accepted() {
    assert_accepted(&pack_closure(capturing_closure()));
}

#[test]
fn pack_closure_descriptor_and_captures_must_agree() {
    assert_error_contains(
        &pack_closure(PackClosureOp {
            captured: vec![],
            values_size: 0,
            mask: ClosureMask::empty(),
            ..capturing_closure()
        }),
        "provided but no captures",
    );
    assert_error_contains(
        &pack_closure(PackClosureOp {
            captured_data_descriptor_id: None,
            ..capturing_closure()
        }),
        "captured_data_descriptor_id is None",
    );
    assert_error_contains(
        &pack_closure(PackClosureOp {
            captured_data_descriptor_id: Some(POINTER_VEC_DESCRIPTOR_ID),
            ..capturing_closure()
        }),
        "is not a Trivial or CapturedData",
    );
}

#[test]
fn pack_closure_captured_data_pointers_must_lie_inside_the_values() {
    let mut descriptors = ObjectDescriptorTable::new();
    // Offsets 0 and 8 need 16 bytes of values; the closure only has 8.
    let captured_data = descriptors.push(
        ObjectDescriptor::new_captured_data(16, PointerMap::from_slots(vec![0, 8]).unwrap())
            .unwrap(),
    );
    let op = PackClosureOp {
        captured_data_descriptor_id: Some(captured_data),
        ..capturing_closure()
    };
    let errors = check_function_well_formedness(
        &pack_closure(op),
        &TestProvider::new(descriptors),
        NO_CONSTANTS,
    );
    assert!(
        errors.iter().any(|e| e
            .message
            .contains("contents end at 16, past the 8-byte region")),
        "{errors:#?}"
    );
}

#[test]
fn pack_closure_mask_and_captured_list_must_match_the_callee() {
    assert_error_contains(
        &pack_closure(PackClosureOp {
            mask: ClosureMask::new(0b11),
            ..capturing_closure()
        }),
        "captured list length 1 does not match mask captured count 2",
    );
    assert_error_contains(
        &pack_closure(PackClosureOp {
            mask: ClosureMask::new(0b10),
            ..capturing_closure()
        }),
        "mask 0x2 sets bits beyond callee param count 1",
    );
    assert_error_contains(
        &pack_closure(PackClosureOp {
            captured: vec![slot(8, 4, 4)],
            values_size: 4,
            ..capturing_closure()
        }),
        "captured[0].size 4 != callee param_slots[0].size 8",
    );
    assert_error_contains(
        &pack_closure(PackClosureOp {
            captured: vec![slot(8, 8, 4)],
            ..capturing_closure()
        }),
        "captured[0].align 4 != callee param_slots[0].align 8",
    );
}

#[test]
fn pack_closure_values_size_and_captured_alignment_are_checked() {
    assert_error_contains(
        &pack_closure(PackClosureOp {
            values_size: 16,
            ..capturing_closure()
        }),
        "values_size 16 != captured layout size 8",
    );
    assert_error_contains(
        &pack_closure(PackClosureOp {
            captured: vec![slot(8, 8, 0)],
            ..capturing_closure()
        }),
        "PackClosure: captured[0]: align 0 must be a power of two",
    );
}

#[test]
fn call_closure_provided_args_are_checked() {
    let call = |provided_args| {
        func_with_single_op(MicroOp::CallClosure(Box::new(CallClosureOp {
            closure_src: FO(0),
            closure_ty: test_closure_ty(),
            provided_args,
        })))
    };
    assert_accepted(&call(vec![slot(8, 8, 8)]));
    assert_error_contains(
        &call(vec![slot(8, 0, 8)]),
        "provided_args[0]: size must be > 0",
    );
    assert_error_contains(&call(vec![slot(8, 8, 3)]), "align 3 must be a power of two");
    assert_error_contains(&call(vec![slot(20, 8, 8)]), "overlaps metadata");
}

#[test]
fn call_closure_at_a_safe_point_accepted() {
    let func = Function {
        code: Code::from_vec(vec![
            MicroOp::CallClosure(Box::new(CallClosureOp {
                closure_src: FO(0),
                closure_ty: test_closure_ty(),
                provided_args: vec![],
            })),
            MicroOp::Return,
        ]),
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
    assert_accepted(&func);
}

/// `CallClosure` operands must lie in the data region `[0, 16)`: metadata is
/// `[16, 40)` and the callee region `[40, 56)`.
#[test]
fn call_closure_operands_confined_to_data_region() {
    let call = |closure_src: u32, arg_offset: u32| Function {
        code: Code::from_vec(vec![
            MicroOp::CallClosure(Box::new(CallClosureOp {
                closure_src: FO(closure_src),
                closure_ty: test_closure_ty(),
                provided_args: vec![slot(arg_offset, 8, 8)],
            })),
            MicroOp::Return,
        ]),
        param_and_local_sizes_sum: 16,
        extended_frame_size: 56,
        ..minimal_func()
    };

    // Both operands together fill the data region exactly.
    assert_accepted(&call(0, 8));

    // Arguments in metadata or the callee region, and a closure pointer in
    // the callee region.
    for (closure_src, arg_offset) in [(0, 16), (0, 40), (40, 8)] {
        assert_error_contains(&call(closure_src, arg_offset), "beyond data region (16)");
    }
    assert_error_contains(&call(40, 8), "closure pointer ends at 48");
}

// ---------------------------------------------------------------------------
// PackClosure captured layout
// ---------------------------------------------------------------------------

/// A `u64` capture from frame slot 0, then a `u8` capture from slot 8, packed
/// at offsets 0 and 8 of a 9-byte values region.
fn scalar_captures() -> Vec<SizedSlot> {
    vec![slot(0, 8, 8), slot(8, 1, 1)]
}

/// A `PackClosure` of `captured` over an unresolved target, into slot 16.
fn pack_op(
    captured: Vec<SizedSlot>,
    captured_layout_id: Option<LayoutId>,
    values_size: u32,
) -> PackClosureOp {
    PackClosureOp {
        dst: FO(16),
        captured_layout_id,
        ..unresolved_capture(captured, values_size)
    }
}

/// The errors for a function packing `op`, against `layouts` and the reserved
/// descriptors.
fn pack_errors(op: PackClosureOp, layouts: ValueLayoutTable) -> Vec<String> {
    let func = Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[16]),
        ..func_with_single_op(MicroOp::PackClosure(Box::new(op)))
    };
    let provider = TestProvider {
        descriptors: ObjectDescriptorTable::new(),
        layouts,
    };
    check_function_well_formedness(&func, &provider, NO_CONSTANTS)
        .into_iter()
        .map(|e| e.message)
        .collect()
}

fn assert_has_error(errors: &[String], needle: &str) {
    assert!(
        errors.iter().any(|e| e.contains(needle)),
        "expected an error containing {needle:?}, got {errors:#?}"
    );
}

#[test]
fn pack_closure_with_captured_layout_accepted() {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 9, &[(0, U64_LAYOUT_ID), (8, U8_LAYOUT_ID)]);
    let errors = pack_errors(pack_op(scalar_captures(), Some(id), 9), layouts);
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn pack_closure_captured_layout_must_exist_and_be_a_struct_over_the_captures() {
    let errors = pack_errors(pack_op(scalar_captures(), None, 9), ValueLayoutTable::new());
    assert_has_error(&errors, "does not match 2 captures");

    let errors = pack_errors(
        pack_op(scalar_captures(), Some(LayoutId::from_usize(1000)), 9),
        ValueLayoutTable::new(),
    );
    assert_has_error(&errors, "unknown captured_layout_id");

    let errors = pack_errors(
        pack_op(scalar_captures(), Some(U64_LAYOUT_ID), 9),
        ValueLayoutTable::new(),
    );
    assert_has_error(&errors, "is not a struct layout");

    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 9, &[(0, U64_LAYOUT_ID)]);
    let errors = pack_errors(pack_op(scalar_captures(), Some(id), 9), layouts);
    assert_has_error(&errors, "has 1 fields for 2 captures");
}

#[test]
fn pack_closure_captured_layout_must_match_the_packed_values() {
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 16, &[(0, U64_LAYOUT_ID), (8, U8_LAYOUT_ID)]);
    let errors = pack_errors(pack_op(scalar_captures(), Some(id), 9), layouts);
    assert_has_error(&errors, "captured layout size 16 != values_size 9");

    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 16, &[(0, U64_LAYOUT_ID), (12, U8_LAYOUT_ID)]);
    let errors = pack_errors(pack_op(scalar_captures(), Some(id), 9), layouts);
    assert_has_error(&errors, "field 1 at offset 12 != packed offset 8");

    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 9, &[(0, U32_LAYOUT_ID), (8, U8_LAYOUT_ID)]);
    let errors = pack_errors(pack_op(scalar_captures(), Some(id), 9), layouts);
    assert_has_error(&errors, "field 0 is (4, 4) but captured[0] is (8, 8)");
}

#[test]
fn pack_closure_captured_pointers_must_be_traced() {
    // A function value is a heap pointer, which the `Trivial` descriptor would
    // leave untraced.
    let mut layouts = ValueLayoutTable::new();
    let id = push_captured_layout(&mut layouts, 8, &[(0, FUNCTION_LAYOUT_ID)]);
    let errors = pack_errors(pack_op(vec![slot(0, 8, 8)], Some(id), 8), layouts);
    assert_has_error(&errors, "captured layout pointer map");
    assert_has_error(&errors, "!= descriptor pointer map");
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
        BcsSize::AtLeast(0),
        LayoutFlags::empty(),
        Box::new([field]),
    )
    .unwrap();
    let id = layouts.push_anonymous(captured_layout);
    let captured = vec![slot(0, 8, 8)];
    let errors = pack_errors(pack_op(captured, Some(id), 8), layouts);
    assert_has_error(&errors, "has a pointer map that differs from its fields");
    assert!(
        !errors
            .iter()
            .any(|error| error.contains("!= descriptor pointer map")),
        "errors: {errors:?}"
    );
}

#[test]
fn pack_closure_captured_layout_must_match_the_callee_parameter_types() {
    // One parameter of type `ty` in an 8-byte slot, so only its layout can
    // disagree with a `u64` capture.
    let errors_for = |ty: InternedType| {
        let callee = FunctionPtr::new(Box::new(Function {
            param_tys: vec![ty],
            ..one_param_callee()
        }));
        let mut layouts = ValueLayoutTable::new();
        let id = push_captured_layout(&mut layouts, 8, &[(0, U64_LAYOUT_ID)]);
        let op = PackClosureOp {
            func_ref: ClosureFuncRef::Resolved(callee),
            ..pack_op(vec![slot(0, 8, 8)], Some(id), 8)
        };
        let errors = pack_errors(op, layouts);
        // SAFETY: the op holding the pointer was dropped by `pack_errors`.
        unsafe { callee.free_unchecked() };
        errors
    };
    assert_has_error(&errors_for(U32_TY), "the callee's parameter has");
    let errors = errors_for(U64_TY);
    assert!(errors.is_empty(), "{errors:#?}");
}

// ---------------------------------------------------------------------------
// Packed slot layout and entry root coverage
// ---------------------------------------------------------------------------

#[test]
fn slots_require_type_sizes_alignments_and_packed_offsets() {
    for bad_slot in [slot(0, 1, 1), slot(0, 8, 1), slot(8, 8, 8)] {
        let parameter = Function {
            param_slots: vec![bad_slot],
            param_region_size: 16,
            param_and_local_sizes_sum: 16,
            extended_frame_size: 40,
            ..one_param_callee()
        };
        let returned = Function {
            return_slots: vec![bad_slot],
            return_tys: one_u64(),
            param_and_local_sizes_sum: 16,
            extended_frame_size: 40,
            ..minimal_func()
        };
        let error = if bad_slot.offset.0 == 8 {
            "offset 8 != packed offset 0"
        } else {
            "!= type layout (8, 8)"
        };
        assert_error_contains(&parameter, error);
        assert_error_contains(&returned, error);
    }
}

#[test]
fn padding_and_parameter_return_storage_reuse_are_valid() {
    static TYS: [InternedType; 3] = [U8_TY, U64_TY, U8_TY];
    let slots = vec![slot(0, 1, 1), slot(8, 8, 8), slot(16, 1, 1)];
    let func = Function {
        param_slots: slots.clone(),
        param_tys: TYS.to_vec(),
        return_slots: slots,
        return_tys: InternedTypeList::new(GlobalArenaPtr::from_static(&TYS[..])),
        param_region_size: 17,
        param_and_local_sizes_sum: 24,
        extended_frame_size: 48,
        ..minimal_func()
    };
    assert_accepted(&func);
    assert_error_contains(
        &Function {
            param_region_size: 24,
            ..func
        },
        "must equal the packed parameter size (17)",
    );
    assert_error_contains(
        &Function {
            param_region_size: 8,
            ..minimal_func()
        },
        "must equal the packed parameter size (0)",
    );
}

#[test]
fn slot_types_must_have_known_shapes() {
    static UNKNOWN: Type = Type::TypeParam { idx: 0 };
    static TYS: [InternedType; 1] = [GlobalArenaPtr::from_static(&UNKNOWN)];
    let func = Function {
        param_tys: TYS.to_vec(),
        return_tys: InternedTypeList::new(GlobalArenaPtr::from_static(&TYS[..])),
        return_slots: vec![slot(0, 8, 8)],
        ..one_param_callee()
    };
    assert_error_contains(&func, "param type 0 has no known size and alignment");
    assert_error_contains(&func, "return type 0 has no known size and alignment");
}

#[test]
fn base_roots_must_fit_one_parameter_not_padding_or_two_parameters() {
    for (params, tys, end) in [
        (vec![slot(0, 1, 1)], vec![U8_TY], 1),
        (vec![slot(0, 1, 1), slot(8, 8, 8)], vec![U8_TY, U64_TY], 16),
        (vec![slot(0, 4, 4), slot(4, 4, 4)], vec![U32_TY, U32_TY], 8),
    ] {
        for zero_frame in [false, true] {
            let func = Function {
                param_slots: params.clone(),
                param_tys: tys.clone(),
                param_region_size: end,
                param_and_local_sizes_sum: 16,
                extended_frame_size: 40,
                zero_frame,
                frame_layout: pointer_slots(&[0]),
                ..minimal_func()
            };
            // The slots are valid; the sole error is root coverage.
            let errors = errors_of(&func);
            assert_eq!(errors.len(), 1, "{errors:#?}");
            assert!(errors[0].contains("not inside one parameter slot"));
        }
    }
    assert_accepted(&Function {
        param_slots: vec![slot(0, 16, 8)],
        param_tys: vec![ref_u64()],
        param_region_size: 16,
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        frame_layout: pointer_slots(&[0]),
        ..minimal_func()
    });
}

#[test]
fn fat_pointer_numeric_half_is_checked_for_reads_and_writes() {
    for op in [
        MicroOp::SlotBorrow {
            dst: FO(0),
            local: FO(16),
        },
        MicroOp::ReadRef {
            ref_ptr: FO(0),
            dst: FO(16),
            size: 8,
        },
    ] {
        let func = Function {
            zero_frame: true,
            frame_layout: pointer_slots(&[8]),
            ..func_with_single_op(op)
        };
        assert_error_contains(&func, "access [8, 16) aliases frame_layout pointer slot 8");
        assert_accepted(&Function {
            frame_layout: pointer_slots(&[0]),
            ..func
        });
    }
    let func = Function {
        safe_point_layouts: SortedSafePointEntries::new(vec![SafePointEntry {
            code_offset: CO(0),
            layout: pointer_slots(&[8]),
        }]),
        ..func_with_single_op(MicroOp::VecPushBack {
            vec_ref: FO(0),
            elem: FO(16),
            elem_size: 8,
            descriptor_id: TRIVIAL_DESCRIPTOR_ID,
        })
    };
    assert_error_contains(&func, "access [8, 16) aliases safe-point pointer slot 8");
}

#[test]
fn typed_values_and_constants_cannot_alias_gc_roots() {
    let cmp = Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[0]),
        ..func_with_single_op(MicroOp::ValueCmp(ValueCmpOp {
            dst: FO(16),
            lhs: FO(0),
            rhs: FO(8),
            ty: U64_TY,
            negate: false,
        }))
    };
    assert_error_contains(&cmp, "access [0, 8) aliases frame_layout pointer slot 0");
    for safe_point in [false, true] {
        let mut constant = func_with_single_op(MicroOp::StoreImmVec {
            dst: FO(0),
            idx: ConstantPoolIndex(0),
        });
        if safe_point {
            constant.safe_point_layouts = SortedSafePointEntries::new(vec![SafePointEntry {
                code_offset: CO(0),
                layout: pointer_slots(&[0]),
            }]);
        } else {
            constant.zero_frame = true;
            constant.frame_layout = pointer_slots(&[0]);
        }
        let errors =
            check_function_well_formedness(&constant, &trivial_descriptors(), &[U64_TY][..]);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(errors[0].message.contains("access [0, 8) aliases"));
    }
}

#[test]
fn non_pointer_aggregate_layout_flag_applies_to_values_and_constants() {
    static PAIR: Type = Type::Nominal {
        module_id: GlobalArenaPtr::from_static(&MODULE_ID),
        name: GlobalArenaPtr::from_static("Pair"),
        ty_args: EMPTY_TYPE_LIST,
    };
    let ty = GlobalArenaPtr::from_static(&PAIR);
    let mut provider = trivial_descriptors();
    let field_id = provider.layout_id(U64_TY).unwrap();
    let pair = ValueLayout::struct_layout(
        &provider,
        Some(ty),
        16,
        8,
        BcsSize::Fixed(16),
        LayoutFlags::NO_POINTERS_NO_PADDING,
        vec![
            FieldValueLayout {
                offset: 0,
                id: field_id,
                name: GlobalArenaPtr::from_static("f"),
            },
            FieldValueLayout {
                offset: 8,
                id: field_id,
                name: GlobalArenaPtr::from_static("f"),
            },
        ]
        .into_boxed_slice(),
    )
    .unwrap();
    provider.layouts.push(pair);
    for op in [
        MicroOp::ValueCmp(ValueCmpOp {
            dst: FO(32),
            lhs: FO(0),
            rhs: FO(16),
            ty,
            negate: false,
        }),
        MicroOp::StoreImmVec {
            dst: FO(0),
            idx: ConstantPoolIndex(0),
        },
    ] {
        let func = Function {
            param_and_local_sizes_sum: 40,
            extended_frame_size: 64,
            zero_frame: true,
            frame_layout: pointer_slots(&[8]),
            ..func_with_single_op(op)
        };
        let errors = check_function_well_formedness(&func, &provider, &[ty][..]);
        assert_eq!(errors.len(), 1, "{errors:#?}");
        assert!(errors[0]
            .message
            .contains("access [0, 16) aliases frame_layout pointer slot 8"));
    }
}

#[test]
fn typed_reference_constant_has_a_non_pointer_offset_half() {
    let func = Function {
        zero_frame: true,
        frame_layout: pointer_slots(&[8]),
        ..func_with_single_op(MicroOp::StoreImmVec {
            dst: FO(0),
            idx: ConstantPoolIndex(0),
        })
    };
    let errors = check_function_well_formedness(&func, &trivial_descriptors(), &[ref_u64()][..]);
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert!(errors[0]
        .message
        .contains("access [8, 16) aliases frame_layout pointer slot 8"));
}

fn comparison_ops(ty: InternedType) -> Vec<MicroOp> {
    vec![
        MicroOp::ValueCmp(ValueCmpOp {
            dst: FO(32),
            lhs: FO(0),
            rhs: FO(16),
            ty,
            negate: false,
        }),
        MicroOp::ValueRefCmp(ValueRefCmpOp {
            dst: FO(32),
            lhs: FO(0),
            rhs: FO(16),
            ty,
            negate: false,
        }),
        MicroOp::JumpValueCmp(JumpValueCmpOp {
            lhs: FO(0),
            rhs: FO(16),
            ty,
            negate: false,
            target: CO(1),
            gas_taken: 0,
            gas_fallthrough: 0,
        }),
        MicroOp::JumpValueRefCmp(JumpValueRefCmpOp {
            lhs: FO(0),
            rhs: FO(16),
            ty,
            negate: false,
            target: CO(1),
            gas_taken: 0,
            gas_fallthrough: 0,
        }),
    ]
}

#[test]
fn all_comparisons_and_constants_require_published_layouts() {
    static VEC: Type = Type::Vector { elem: U64_TY };
    let ty = GlobalArenaPtr::from_static(&VEC);
    let mut provider = trivial_descriptors();
    assert_eq!(provider.size_and_align(ty), Some((8, 8)));
    let mut ops = comparison_ops(ty);
    ops.push(MicroOp::StoreImmVec {
        dst: FO(0),
        idx: ConstantPoolIndex(0),
    });
    for op in &ops {
        let func = Function {
            param_and_local_sizes_sum: 40,
            extended_frame_size: 64,
            ..func_with_single_op(op.clone())
        };
        let errors = check_function_well_formedness(&func, &provider, &[ty][..]);
        assert!(!errors.is_empty());
        assert!(
            errors
                .iter()
                .all(|e| e.message.contains("no published layout")),
            "{errors:#?}"
        );
    }
    let elem_id = provider.layout_id(U64_TY).unwrap();
    provider
        .layouts
        .push(ValueLayout::vector(ty, elem_id, TRIVIAL_DESCRIPTOR_ID));
    for op in ops {
        let func = Function {
            param_and_local_sizes_sum: 40,
            extended_frame_size: 64,
            ..func_with_single_op(op)
        };
        let errors = check_function_well_formedness(&func, &provider, &[ty][..]);
        assert!(errors.is_empty(), "{errors:#?}");
    }
}

#[test]
fn enum_field_tables_cannot_address_the_tag() {
    for offset in [0, 7, 8, 16] {
        let offsets = vec![None, Some(offset)].into_boxed_slice();
        for op in [
            MicroOp::EnumBorrowVariantFieldByTag {
                enum_ref: FO(0),
                dst: FO(16),
                offsets: offsets.clone(),
            },
            MicroOp::EnumReadVariantFieldByTag {
                enum_ref: FO(0),
                dst: FO(16),
                size: 8,
                offsets: offsets.clone(),
            },
            MicroOp::EnumWriteVariantFieldByTag {
                enum_ref: FO(0),
                src: FO(16),
                size: 8,
                offsets: offsets.clone(),
            },
        ] {
            let func = Function {
                param_and_local_sizes_sum: 32,
                extended_frame_size: 56,
                ..func_with_single_op(op)
            };
            if offset < 8 {
                assert_error_contains(&func, "is below ENUM_DATA_OFFSET (8)");
            } else {
                assert_accepted(&func);
            }
        }
    }
    assert_accepted(&func_with_single_op(MicroOp::HeapMoveTo8 {
        heap_ptr: FO(0),
        src: FO(8),
        offset: 0,
    }));
}

/// A `PackClosure` of `captured` over an unresolved target. Three captures
/// get the standard `u8, u64, u8` layout, any other number the `u64` layout.
fn unresolved_capture(captured: Vec<SizedSlot>, values_size: u32) -> PackClosureOp {
    let (_, one_u64, u8_u64_u8) = standard_layouts();
    let captured_layout_id = match captured.len() {
        0 => None,
        3 => Some(u8_u64_u8),
        _ => Some(one_u64),
    };
    static CALLEE_REF: FunctionRef = FunctionRef {
        module_id: GlobalArenaPtr::from_static(&MODULE_ID),
        func_name: GlobalArenaPtr::from_static("callee"),
        ty_args: EMPTY_TYPE_LIST,
    };
    PackClosureOp {
        dst: FO(0),
        func_ref: ClosureFuncRef::Unresolved(GlobalArenaPtr::from_static(&CALLEE_REF)),
        mask: ClosureMask::new_for_leading(captured.len())
            .expect("a mask covers at most 64 captures"),
        persistent: false,
        captured_data_descriptor_id: (!captured.is_empty()).then_some(TRIVIAL_DESCRIPTOR_ID),
        values_size,
        captured_layout_id,
        captured,
    }
}

#[test]
fn capture_size_accounts_for_alignment_not_source_offsets_or_final_padding() {
    assert_accepted(&pack_closure(unresolved_capture(vec![], 0)));
    assert_error_contains(
        &pack_closure(unresolved_capture(vec![], 1)),
        "!= captured layout size 0",
    );
    let captures = vec![slot(17, 1, 1), slot(8, 8, 8), slot(18, 1, 1)];
    assert_accepted(&pack_closure(unresolved_capture(captures.clone(), 17)));
    for wrong_size in [10, 24] {
        assert_error_contains(
            &pack_closure(unresolved_capture(captures.clone(), wrong_size)),
            "!= captured layout size 17",
        );
    }
}

#[test]
fn capture_size_cannot_wrap_during_alignment_or_addition() {
    for captures in [vec![slot(0, u32::MAX, 1), slot(0, 1, 1)], vec![
        slot(0, u32::MAX, 1),
        slot(0, 8, 8),
    ]] {
        let func = Function {
            param_and_local_sizes_sum: 1usize << 32,
            extended_frame_size: (1usize << 32) + 24,
            ..pack_closure(unresolved_capture(captures, 0))
        };
        // The stand-in layout does not describe these captures, so only the
        // overflow report is counted.
        let errors = errors_of(&func);
        let overflows = errors
            .iter()
            .filter(|e| e.contains("captured layout size exceeds u32"));
        assert_eq!(overflows.count(), 1, "{errors:#?}");
    }
}

#[test]
fn closure_sources_must_end_within_caller_data() {
    let call = |sources| Function {
        extended_frame_size: 64,
        ..func_with_single_op(MicroOp::CallClosure(Box::new(CallClosureOp {
            closure_src: FO(0),
            closure_ty: test_closure_ty(),
            provided_args: sources,
        })))
    };
    assert_accepted(&call(vec![slot(16, 8, 8)])); // ends exactly at data boundary
    assert_error_contains(
        &call(vec![slot(56, 8, 8), slot(48, 8, 8)]),
        "beyond data region (24)",
    );
    assert_error_contains(&call(vec![slot(20, 8, 1)]), "beyond data region (24)");
    assert_accepted(&Function {
        extended_frame_size: 64,
        ..func_with_single_op(MicroOp::Move8 {
            src: FO(56),
            dst: FO(48),
        })
    });
}

#[test]
fn logical_destinations_reject_duplicates_and_allow_in_place_accesses() {
    assert_accepted(&func_with_single_op(MicroOp::DeepCopyHeapPtrs {
        base: FO(8),
        pointers: owned_slots(&[0, 8]),
    }));
    assert_error_contains(
        &func_with_single_op(MicroOp::VecUnpack(Box::new(VecUnpackOp {
            src: FO(16),
            dsts: vec![FO(0), FO(0)],
            elem_size: 8,
        }))),
        "destinations [0, 8) and [0, 8) overlap",
    );
    assert_accepted(&func_with_single_op(MicroOp::AddU64 {
        dst: FO(0),
        lhs: FO(0),
        rhs: FO(0),
    }));
    assert_accepted(&func_with_single_op(MicroOp::Move {
        dst: FO(4),
        src: FO(0),
        size: 8,
    }));
    assert_accepted(&func_with_single_op(MicroOp::HeapBorrow {
        dst: FO(0),
        obj_ref: FO(0),
        offset: 8,
    }));
}

#[test]
fn direct_call_checks_the_final_return_end() {
    let callee = Function {
        return_slots: vec![slot(0, 8, 8), slot(8, 8, 8)],
        return_tys: two_u64(),
        param_and_local_sizes_sum: 16,
        extended_frame_size: 40,
        ..minimal_func()
    };
    assert_accepted(&callee);
    let callee = FunctionPtr::new(Box::new(callee));
    let call = MicroOp::CallByPtr { ptr: callee };
    let caller = Function {
        extended_frame_size: 56,
        ..func_with_single_op(call)
    };
    assert_error_contains(
        &caller,
        "callee return slot 1 [8, 16) exceeds the callee region (8)",
    );
    assert_accepted(&Function {
        extended_frame_size: 64,
        ..caller
    });
    // SAFETY: every op holding the pointer has been dropped.
    unsafe { callee.free_unchecked() };
}

// ---------------------------------------------------------------------------
// Pointer maps with nested values
// ---------------------------------------------------------------------------

/// Publishes a 24-byte struct of three function pointers. Its 12 bytes of direct
/// offsets exceed the 8-byte threshold for inlining a child map.
fn three_pointer_tables() -> (TestProvider, LayoutId) {
    let mut layouts = ValueLayoutTable::new();
    let three = push_captured_layout(&mut layouts, 24, &[
        (0, FUNCTION_LAYOUT_ID),
        (8, FUNCTION_LAYOUT_ID),
        (16, FUNCTION_LAYOUT_ID),
    ]);
    let tables = TestProvider {
        descriptors: ObjectDescriptorTable::new(),
        layouts,
    };
    (tables, three)
}

/// Builds a pointer map from values supplied in ascending offset order.
fn map_of_values(tables: &TestProvider, values: &[(u32, LayoutId)]) -> PointerMap {
    let mut builder = PointerMapBuilder::new(tables);
    for &(offset, id) in values {
        builder.push_value(offset, id).unwrap();
    }
    builder.finish()
}

/// A frame layout holding the values `(offset, layout)`.
fn frame_values(tables: &TestProvider, values: &[(u32, LayoutId)]) -> FrameLayoutInfo {
    FrameLayoutInfo::new(map_of_values(tables, values))
}

/// The frame has 64 bytes of locals followed by metadata at `[64, 88)`.
/// `ForceGC` is the only safe point.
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

fn messages(func: &Function, tables: &TestProvider) -> Vec<String> {
    check_function_well_formedness(func, tables, NO_CONSTANTS)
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
    assert_has_error(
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
    assert_has_error(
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
    assert_has_error(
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
        assert_has_error(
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

/// A 24-byte nested entry fits in the second argument at offset 8. At offset 0 it
/// crosses the argument boundary.
#[test]
fn native_map_value_spanning_two_args_is_rejected() {
    let (tables, three) = three_pointer_tables();
    let args = [(0, 8), (8, 24)];
    let func = native_call_func(&args, map_of_values(&tables, &[(0, three)]));
    assert_has_error(
        &messages(&func, &tables),
        "native ABI: pointer map traces [0, 24), which is not inside one arg",
    );

    let func = native_call_func(&args, map_of_values(&tables, &[(8, three)]));
    let errors = messages(&func, &tables);
    assert!(errors.is_empty(), "errors: {errors:?}");
}

/// A function with 40 bytes of locals (metadata at `[40, 64)`) that copies the
/// pointers of one value at `base`.
fn deep_copy_func(base: u32, pointers: OwnedPointers) -> Function {
    Function {
        code: Code::from_vec(vec![
            MicroOp::DeepCopyHeapPtrs {
                base: FO(base),
                pointers,
            },
            MicroOp::Return,
        ]),
        param_and_local_sizes_sum: 40,
        extended_frame_size: 88,
        ..minimal_func()
    }
}

/// Both forms of `DeepCopyHeapPtrs` require an 8-byte-aligned base. With
/// `OneSlot(4)`, a base of 4 is invalid even though the slot starts at 8.
#[test]
fn deep_copy_with_a_misaligned_base_is_rejected() {
    let (tables, three) = three_pointer_tables();
    let map = || OwnedPointers::Map(Box::new(map_of_values(&tables, &[(0, three)])));
    for (pointers, span) in [
        (OwnedPointers::OneSlot(0), "[4, 12)"),
        (OwnedPointers::OneSlot(4), "[4, 16)"),
        (map(), "[4, 28)"),
    ] {
        assert_has_error(
            &messages(&deep_copy_func(4, pointers), &tables),
            &format!("access {span} is not 8-byte aligned"),
        );
    }
    for pointers in [OwnedPointers::OneSlot(0), map()] {
        let errors = messages(&deep_copy_func(8, pointers), &tables);
        assert!(errors.is_empty(), "errors: {errors:?}");
    }
}

/// The pointer slots at 32 and 64 lie on opposite sides of the frame metadata.
/// The checker must reject the copy because its full span crosses the metadata.
#[test]
fn deep_copy_of_a_value_spanning_metadata_is_rejected() {
    let (tables, _) = three_pointer_tables();
    let map = OwnedPointers::Map(Box::new(PointerMap::from_slots(vec![0, 32]).unwrap()));
    assert_eq!(messages(&deep_copy_func(32, map), &tables), [
        "access [32, 72) overlaps metadata [40, 64)"
    ]);
}

/// Frame, safe-point, native argument, and deep-copy maps all refer to the
/// same nested struct. Each must pass with its layout and fail without it.
#[test]
fn pointer_maps_with_an_unknown_layout_are_rejected() {
    let (tables, three) = three_pointer_tables();
    let without_layouts = TestProvider {
        descriptors: ObjectDescriptorTable::new(),
        layouts: ValueLayoutTable::new(),
    };
    let empty = FrameLayoutInfo::empty;
    let frame = || frame_values(&tables, &[(0, three)]);
    let map = || map_of_values(&tables, &[(0, three)]);
    for (func, prefix) in [
        (safe_point_func(frame(), empty()), "frame_layout"),
        (safe_point_func(empty(), frame()), "safe_point_layouts"),
        (native_call_func(&[(0, 24)], map()), "native ABI"),
        (
            deep_copy_func(0, OwnedPointers::Map(Box::new(map()))),
            "DeepCopyHeapPtrs",
        ),
    ] {
        let errors = messages(&func, &tables);
        assert!(errors.is_empty(), "{prefix}: {errors:#?}");
        assert_has_error(
            &messages(&func, &without_layouts),
            &format!("{prefix}: invalid pointer map"),
        );
    }
}

/// With three pointers, the nested struct is valid and `StoreRandomU64`
/// overwrites a pointer slot. With one pointer, the struct's map is too small
/// for a nested entry. The checker must report only the map error in that case.
#[test]
fn scalar_operands_are_not_checked_against_an_invalid_frame_map() {
    let (tables, three) = three_pointer_tables();
    let func = Function {
        code: Code::from_vec(vec![
            MicroOp::StoreRandomU64 { dst: FO(0) },
            MicroOp::Return,
        ]),
        safe_point_layouts: SortedSafePointEntries::empty(),
        ..safe_point_func(
            frame_values(&tables, &[(0, three)]),
            FrameLayoutInfo::empty(),
        )
    };
    assert_eq!(messages(&func, &tables), [
        "access [0, 8) aliases frame_layout pointer slot 0"
    ]);

    let mut layouts = ValueLayoutTable::new();
    let one = push_captured_layout(&mut layouts, 24, &[(0, FUNCTION_LAYOUT_ID)]);
    assert_eq!(one, three);
    let one_pointer = TestProvider {
        descriptors: ObjectDescriptorTable::new(),
        layouts,
    };
    let errors = messages(&func, &one_pointer);
    assert_eq!(errors.len(), 1, "errors: {errors:#?}");
    assert_has_error(&errors, "frame_layout: invalid pointer map");
}

/// These layouts place scalar fields at two nesting depths.
///
/// ```text
/// struct Inner { count: u64, a: ||, b: ||, c: || }     // 32 bytes
/// struct Outer { id: u64, first: Inner, second: Inner } // 72 bytes
/// ```
fn tables_with_scalar_fields() -> (TestProvider, LayoutId) {
    let mut layouts = ValueLayoutTable::new();
    let inner = push_captured_layout(&mut layouts, 32, &[
        (0, U64_LAYOUT_ID),
        (8, FUNCTION_LAYOUT_ID),
        (16, FUNCTION_LAYOUT_ID),
        (24, FUNCTION_LAYOUT_ID),
    ]);
    let outer = push_captured_layout(&mut layouts, 72, &[
        (0, U64_LAYOUT_ID),
        (8, inner),
        (40, inner),
    ]);
    let tables = TestProvider {
        descriptors: ObjectDescriptorTable::new(),
        layouts,
    };
    (tables, outer)
}

/// `Outer` occupies `[8, 80)`. In both frame and safe-point maps, the numeric
/// half of a reference may start at a scalar field (8, 16, or 48) or just past
/// the struct (80). The checker rejects each of the six pointer offsets.
#[test]
fn scalar_operands_may_overlap_only_the_scalars_of_a_nested_value() {
    let (tables, outer) = tables_with_scalar_fields();
    assert_eq!(map_of_values(&tables, &[(8, outer)]).nested().len(), 1);
    // `vec_ref` is a 16-byte reference whose numeric half is at `offset`.
    let push_back = |offset: u32, frame, safe_point| Function {
        code: Code::from_vec(vec![
            MicroOp::VecPushBack {
                vec_ref: FO(offset - 8),
                elem: FO(88),
                elem_size: 8,
                descriptor_id: TRIVIAL_DESCRIPTOR_ID,
            },
            MicroOp::Return,
        ]),
        param_and_local_sizes_sum: 96,
        extended_frame_size: 120,
        ..safe_point_func(frame, safe_point)
    };
    let nested = || frame_values(&tables, &[(8, outer)]);
    let in_frame = |offset| push_back(offset, nested(), FrameLayoutInfo::empty());
    let in_safe_point = |offset| push_back(offset, FrameLayoutInfo::empty(), nested());
    for scalar in [8, 16, 48, 80] {
        for func in [in_frame(scalar), in_safe_point(scalar)] {
            let errors = messages(&func, &tables);
            assert!(errors.is_empty(), "scalar at {scalar}: {errors:#?}");
        }
    }
    for pointer in [24, 32, 40, 56, 64, 72] {
        for (func, map) in [
            (in_frame(pointer), "frame_layout"),
            (in_safe_point(pointer), "safe-point"),
        ] {
            assert_has_error(
                &messages(&func, &tables),
                &format!("aliases {map} pointer slot {pointer}"),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Specification / implementation consistency
// ---------------------------------------------------------------------------

/// A check id has at least two hyphen-separated parts, each containing only
/// lowercase ASCII letters or digits, as in `gc-base-map-valid`.
fn is_check_id(s: &str) -> bool {
    s.contains('-')
        && s.split('-').all(|word| {
            !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

/// The ids in a comma-separated list, or `None` if any item is not an id. A
/// trailing comma is allowed, for a list that continues on the next line.
fn parse_ids(list: &str) -> Option<Vec<String>> {
    let list = list.trim().trim_end_matches(',');
    list.split(',')
        .map(|item| is_check_id(item.trim()).then(|| item.trim().to_string()))
        .collect()
}

/// Every check in the spec tables is cited at least once where it is
/// evaluated, and every cited id is specified. A spec row is a module doc
/// line ``//! | `gc-base-map-valid` | ...``. A citation is a `//` comment opening
/// with a bracketed id list such as `[gc-base-map-valid]`; a list that does not
/// close its bracket continues on the following comment lines.
#[test]
fn every_specified_check_is_implemented_and_vice_versa() {
    use std::collections::BTreeSet;
    let source = include_str!("../src/function_well_formedness.rs");
    let mut specified = BTreeSet::new();
    let mut cited = BTreeSet::new();
    // Whether the previous line left a citation list open.
    let mut open = false;
    for line in source.lines().map(str::trim_start) {
        if let Some(row) = line.strip_prefix("//! | ") {
            let id = row.split(' ').next().unwrap_or("").trim_matches('`');
            if is_check_id(id) {
                specified.insert(id.to_string());
            }
            continue;
        }
        let Some(body) = line.strip_prefix("// ") else {
            open = false;
            continue;
        };
        let list = match (open, body.trim_start().strip_prefix('[')) {
            (false, Some(list)) => list,
            (true, _) => body,
            (false, None) => continue,
        };
        let (list, closed) = match list.split_once(']') {
            Some((list, rest)) if rest.trim().is_empty() => (list, true),
            Some(_) => {
                open = false;
                continue;
            },
            None => (list, false),
        };
        match parse_ids(list) {
            Some(ids) => {
                cited.extend(ids);
                open = !closed;
            },
            None => open = false,
        }
    }
    assert!(!specified.is_empty() && !cited.is_empty());
    let unimplemented: Vec<_> = specified.difference(&cited).collect();
    let unspecified: Vec<_> = cited.difference(&specified).collect();
    assert!(
        unimplemented.is_empty(),
        "specified but never cited: {unimplemented:?}"
    );
    assert!(
        unspecified.is_empty(),
        "cited but not in the spec: {unspecified:?}"
    );
}
