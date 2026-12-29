// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

pub mod abilities;
pub mod align;
pub mod cell;
mod error;
mod framework_symbols;
mod function;
mod function_well_formedness;
mod gas;
mod instruction;
pub mod interner;
pub mod memory;
pub mod native;
mod object_descriptor;
pub mod perturb;
mod pointer_map;
mod prepared_module;
pub mod root_pool;
pub mod storage;
pub mod types;
pub mod value_format;
pub mod value_layout;
pub mod vm_error;

pub use align::{
    align_max, align_up, align_up_u32, checked_align_max, checked_align_up, checked_align_up_u32,
    MAX_ALIGN,
};
pub use error::{ExecutionError, ExecutionErrorKind, ExecutionResult, IntoExecutionError};
pub use framework_symbols::FrameworkSymbols;
pub use function::{
    BytecodeOffset, Code, FrameLayoutInfo, Function, FunctionPtr, SafePointEntry,
    SortedSafePointEntries,
};
pub use function_well_formedness::{
    assert_function_well_formed, check_function_well_formedness, WellFormednessError,
};
pub use gas::{
    GasMeter, InterruptListener, InterruptSource, MeteringError, NoInterrupts,
    INTERRUPT_INTERVAL_GAS_UNITS,
};
pub use instruction::{
    captured_values_size, next_captured_value_offset, CallClosureOp, ClosureFuncRef, CmpKind,
    CodeOffset, DescriptorId, FrameOffset, FrameOperandAccess, IntBinaryOp, IntCastOp, IntCmpOp,
    IntNegateOp, IntOperand, IntShiftOp, IntTy, IntWidth, JumpIntCmpOp, JumpValueCmpOp,
    JumpValueRefCmpOp, MicroOp, OperandKind, OperandLayoutError, OwnedPointers, PackClosureOp,
    ShiftOperand, SizedSlot, ValueCmpOp, ValueRefCmpOp, VecPackOp, VecUnpackOp,
    CAPTURED_DATA_BLOB_SIZE_OFFSET, CAPTURED_DATA_LAYOUT_ID_OFFSET, CAPTURED_DATA_TAG_MATERIALIZED,
    CAPTURED_DATA_TAG_MATERIALIZED_RAW, CAPTURED_DATA_TAG_OFFSET, CAPTURED_DATA_TAG_RAW,
    CAPTURED_DATA_VALUES_OFFSET, CAPTURED_DATA_VALUES_SIZE_OFFSET,
    CLOSURE_CAPTURED_DATA_PTR_OFFSET, CLOSURE_DATA_SIZE, CLOSURE_FLAGS_OFFSET,
    CLOSURE_FLAG_PERSISTENT, CLOSURE_FUNC_REF_OFFSET, CLOSURE_FUNC_REF_SIZE, CLOSURE_MASK_OFFSET,
    ENUM_DATA_OFFSET, ENUM_TAG_OFFSET, FRAME_METADATA_SIZE, FUNC_REF_PAYLOAD_OFFSET,
    FUNC_REF_TAG_OFFSET, FUNC_REF_TAG_RESOLVED, FUNC_REF_TAG_UNRESOLVED, OBJECT_HEADER_SIZE,
    VEC_DATA_OFFSET, VEC_LENGTH_OFFSET,
};
pub use interner::{
    module_id_of, struct_tag_of, type_tag_of, view_function_ref, view_module_id, FunctionRef,
    InternedFunctionRef, Interner, ModuleId, TypeSubstitutionError,
};
pub use move_binary_format::file_format::{ConstantPoolIndex, FunctionDefinitionIndex};
pub use object_descriptor::{
    DescriptorAndLayoutTables, DescriptorProvider, ObjectDescriptor, ObjectDescriptorInner,
    ObjectDescriptorTable, CLOSURE_DESCRIPTOR_ID, POINTER_VEC_DESCRIPTOR_ID,
    RESERVED_DESCRIPTOR_COUNT, TRIVIAL_DESCRIPTOR_ID,
};
pub use perturb::{
    run_with_limit_rule, OptPass, PerturbCell, PerturbConfig, PerturbCounter, PerturbRng,
    PerturbSpecError, PerturbStash, ResourceLimit,
};
pub use pointer_map::{MapEntry, NestedValue, PointerMap, PointerMapBuilder, PointerMapError};
pub use prepared_module::{
    intern_sig_token, intern_struct_tag, intern_type_tag, ConstantPoolProvider, FieldDecl,
    FunctionInstantiationSignature, FunctionSignature, NominalFields, PreparedModule,
    PreparedModuleError, VariantDecl,
};
pub use root_pool::{ObjectHandle, ReferenceHandle, RootPool};
pub use storage::{
    nominal_tag, GroupSize, GroupSlot, ModuleProvider, NoModuleProvider, NoResourceProvider,
    ReadPin, ResourceProvider, ResourceProviderError, SlotMetadataContext, StorageRead,
};
pub use types::{convert_mut_to_immut_ref, is_assignable, is_nominal, strip_ref};
pub use value_format::FormatOptions;
pub use value_layout::{
    reserved_layout_id, reserved_layouts, BcsSize, FieldValueLayout, LayoutFlags, LayoutId,
    LayoutKind, LayoutProvider, ValueLayout, ValueLayoutTable, VariantValueLayout,
};
pub use vm_error::{CallFrame, ErrorLocation, VMInternalError, VMResult};
