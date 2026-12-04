// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Static well-formedness checker for lowered [`Function`] bodies.
//!
//! The loader runs [`check_function_well_formedness`] on every lowered function
//! before it is cached, so a rejected lowering is never executed. Any error it
//! reports is an invariant violation. Test harnesses that build `Function`s by
//! hand call [`assert_function_well_formed`].
//!
//! Each check below has an id, such as `code-nonempty`. The implementation
//! cites the id in brackets at the line that evaluates the check, as
//! `[code-nonempty]`. A citation can name several ids, separated by commas,
//! and continue on the next comment line. A test checks that every check is
//! cited and every citation is specified.
//!
//! Every violation is reported, except that a check is skipped when a check it
//! depends on has failed; that failure is reported.
//!
//! The checker is unmetered, so its cost must stay linear, or at worst
//! `O(n * log(n))`.
//!
//! # Notation
//!
//! For a function `F`:
//!
//! | Symbol                | Meaning                                                                                                 |
//! |-----------------------|---------------------------------------------------------------------------------------------------------|
//! | `code`                | `F.code.ops()`; `code_len = len(code)`; `code[pc]` is the op at `pc`                                    |
//! | `origins`             | `F.code.origins()`, one bytecode offset per op, or empty                                                |
//! | `data_size`           | `F.param_and_local_sizes_sum`                                                                           |
//! | `META_SIZE`           | `FRAME_METADATA_SIZE` (24)                                                                              |
//! | `frame_size`          | `data_size + META_SIZE`, which is `F.frame_size()`                                                      |
//! | `ext_size`            | `F.extended_frame_size`                                                                                 |
//! | `param_size`          | `F.param_region_size`                                                                                   |
//! | `MAX_ALIGN`           | the largest alignment a slot may have (8)                                                               |
//! | `PTR`                 | `PTR_SLOT`: the `(width, align)` of a heap-pointer slot, currently `(8, 8)`                             |
//! | `Data`                | `[0, data_size)`: parameters and locals                                                                 |
//! | `Meta`                | `[data_size, frame_size)`: saved pc, fp, and function pointer, written only by call and return          |
//! | `Callee`              | `[frame_size, ext_size)`: the callee's argument and return region; the callee's fp is `fp + frame_size` |
//! | `params`, `param_tys` | `F.param_slots` and the matching types                                                                  |
//! | `rets`, `ret_tys`     | `F.return_slots` and the matching types                                                                 |
//! | `base`                | `F.frame_layout.heap_ptr_offsets`: pointer slots the GC scans at every pc                               |
//! | `safe_points`         | `F.safe_point_layouts.entries()`: `(code_offset, heap_ptr_offsets)` pairs                               |
//! | `desc(id)`            | the descriptor for `id`, or none                                                                        |
//! | `shape(ty)`           | `(width, align)` of `ty`, intrinsic or from a published layout, or none                                 |
//! | `layout(ty)`          | the published `ValueLayout` for `ty`, or none                                                           |
//! | `const_ty(idx)`       | the type of constant `idx` in `F`'s module, or none                                                     |
//!
//! A **slot** or **access** is `(offset, width, align)`, with `offset` counted
//! from the frame pointer; `end = offset + width`.
//!
//! A slot is **well-formed** iff `width > 0`, `align` is a power of two with
//! `align <= MAX_ALIGN`, and `offset mod align = 0`.
//!
//! An access is **valid** iff `end <= ext_size`, `[offset, end)` does not
//! intersect `Meta`, and `offset mod align = 0`. The bound is `ext_size`, not
//! `data_size`, because arguments and return values pass through `Callee`.
//!
//! A slot list is **ascending and disjoint** iff `end_i <= offset_{i+1}` for
//! every consecutive pair.
//!
//! For shapes `(width_0, align_0) .. (width_{n-1}, align_{n-1})`, **`pack`** is
//! the slots `(offset_i, width_i, align_i)`, with `end_i = offset_i + width_i`,
//! where:
//!
//! - `offset_0 = 0`, and `offset_i` (`i > 0`) is the least multiple of
//!   `align_i` with `offset_i >= end_{i-1}`;
//! - the size is `end_{n-1}`, or 0 when `n = 0`;
//! - it is defined only if every `width_i > 0`, every `align_i` is a power of
//!   two with `align_i <= MAX_ALIGN`, and every `offset_i` and `end_i` fits in
//!   `u32`.
//!
//! For a type list, `pack` applies to the types' shapes and is undefined if any
//! shape is none. A condition on an undefined `pack` does not hold.
//!
//! # Checks
//!
//! ## Function shape
//!
//! | Id                            | Condition                                       | Rationale                                                                       |
//! |-------------------------------|-------------------------------------------------|---------------------------------------------------------------------------------|
//! | `code-nonempty`               | `code_len >= 1`                                 | the bytecode verifier rejects an empty function body                            |
//! | `code-last-op-no-fallthrough` | `!code[code_len - 1].falls_through()`           | an op that falls through continues at `pc + 1`; a call returns to `call_pc + 1` |
//! | `code-origins-match`          | `len(origins) = 0` or `len(origins) = code_len` | a partial table would attribute errors to the wrong bytecode offsets            |
//! | `frame-holds-metadata`        | `frame_size <= ext_size`                        |                                                                                 |
//! | `frame-param-region-in-data`  | `param_size <= data_size`                       |                                                                                 |
//! | `frame-metadata-aligned`      | `data_size mod MAX_ALIGN = 0`                   | `Meta` is written with aligned `u64` stores                                     |
//! | `frame-callee-fp-aligned`     | `frame_size mod MAX_ALIGN = 0`                  | a callee's frame pointer is `fp + frame_size`                                   |
//!
//! ## Parameter and return slots
//!
//! | Id                              | Condition                                         | Rationale                                                                                 |
//! |---------------------------------|---------------------------------------------------|-------------------------------------------------------------------------------------------|
//! | `param-one-slot-per-type`       | `len(params) = len(param_tys)`                    |                                                                                           |
//! | `param-slots-well-formed`       | every slot in `params` is well-formed             |                                                                                           |
//! | `param-slots-in-param-region`   | every slot in `params` has `end <= param_size`    | callers write each parameter at its slot, then the callee zeroes `[param_size, ext_size)` |
//! | `param-slots-follow-convention` | `params` equals the slots of `pack(param_tys)`    | implies ascending, disjoint slots; callers calculate this layout independently            |
//! | `param-region-exact`            | `param_size` equals the size of `pack(param_tys)` |                                                                                           |
//! | `ret-one-slot-per-type`         | `len(rets) = len(ret_tys)`                        |                                                                                           |
//! | `ret-slots-well-formed`         | every slot in `rets` is well-formed               |                                                                                           |
//! | `ret-slots-in-data`             | every slot in `rets` has `end <= data_size`       |                                                                                           |
//! | `ret-slots-follow-convention`   | `rets` equals the slots of `pack(ret_tys)`        | parameters and returns reuse storage and are checked separately                           |
//!
//! ## GC layouts
//!
//! | Id                                  | Condition                                                                                                                                      | Rationale                                                         |
//! |-------------------------------------|------------------------------------------------------------------------------------------------------------------------------------------------|-------------------------------------------------------------------|
//! | `gc-base-slots-valid`               | every `offset` in `base` is a valid access `(offset, PTR.width, PTR.align)`                                                                    |                                                                   |
//! | `gc-base-sorted`                    | `base` is strictly increasing                                                                                                                  |                                                                   |
//! | `gc-base-initialized-at-entry`      | for each `offset` in `base`: if `offset < param_size`, `[offset, offset + PTR.width)` fits within one parameter slot; otherwise `F.zero_frame` | argument copies do not initialize padding between parameter slots |
//! | `gc-safe-points-sorted`             | the `code_offset`s of `safe_points` are strictly increasing                                                                                    |                                                                   |
//! | `gc-safe-points-at-allocating-ops`  | every `code_offset < code_len` and `code[code_offset].is_allocating()`                                                                         |                                                                   |
//! | `gc-safe-point-slots-valid`         | every entry's `heap_ptr_offsets` is strictly increasing, and each `offset` in it is a valid access `(offset, PTR.width, PTR.align)`            |                                                                   |
//! | `gc-safe-points-disjoint-from-base` | no offset is in both an entry's `heap_ptr_offsets` and `base`                                                                                  |                                                                   |
//!
//! ## Operand accesses
//!
//! For every `pc` and every `(offset, kind, access)` reported by
//! `code[pc].for_each_frame_operand` (see `instruction::operands`). The
//! operand's `(width, align)` is fixed by its kind, or comes from the published
//! layout for `Value(ty)` and `Constant(idx)`.
//!
//! | Id                                    | Condition                                                                                                           | Rationale                                                            |
//! |---------------------------------------|---------------------------------------------------------------------------------------------------------------------|----------------------------------------------------------------------|
//! | `operand-access-valid`                | the access `(offset, width, align)` is valid                                                                        |                                                                      |
//! | `operand-compared-type-has-layout`    | for every op with `compared_type() = Some(ty)`, `layout(ty)` exists                                                 | reference comparisons also interpret their pointee using this layout |
//! | `operand-compared-type-not-reference` | for every op with `compared_type() = Some(ty)`, `ty` is not a reference type                                        |                                                                      |
//! | `operand-constant-exists`             | for `Constant(idx)`, `const_ty(idx)` exists                                                                         |                                                                      |
//! | `operand-constant-has-layout`         | for `Constant(idx)`, `layout(const_ty(idx))` exists                                                                 |                                                                      |
//! | `operand-scalar-not-gc-root`          | every known non-pointer operand range is disjoint from every root range in `base` and the safe-point layout at `pc` | applies to both reads and writes; see ranges below                   |
//!
//! Known non-pointer ranges, relative to the operand start:
//!
//! - `Bool`, `Int`, `Address`: the entire operand;
//! - `FatPtr`, or a typed operand with `LayoutKind::Ref`: `[8, 16)`;
//! - `Value`/`Constant` with `NO_POINTERS_NO_PADDING`: the entire operand.
//!
//! Raw `Bytes` and other aggregate layouts add no non-pointer ranges.
//!
//! ## Instruction-local invariants
//!
//! | Id                        | Condition                                                                                        | Rationale                                                                               |
//! |---------------------------|--------------------------------------------------------------------------------------------------|-----------------------------------------------------------------------------------------|
//! | `op-imm-divisor-nonzero`  | `DivU64Imm`, `ModU64Imm`: `imm != 0`                                                             | lowering emits the checked op when the immediate may be zero, so this is a lowering bug |
//! | `op-imm-shift-in-range`   | `ShlU64Imm`, `ShrU64Imm`: `imm < 64`                                                             | lowering emits the checked op when the amount may be out of range                       |
//! | `op-bitwise-unsigned`     | `IntBitAnd`, `IntBitOr`, `IntBitXor`: `rhs` is unsigned                                          | the bytecode verifier allows bitwise ops only on unsigned integers                      |
//! | `op-shift-unsigned`       | `IntShl`, `IntShr`: `ty` is unsigned                                                             | the bytecode verifier allows shifts only on unsigned integers                           |
//! | `op-negate-signed`        | `IntNegate`: `ty` is signed                                                                      | the bytecode verifier allows negation only on signed integers                           |
//! | `op-copy-width-nonzero`   | `size > 0`, or `elem_size > 0`, for the ops listed below                                         | every Move value is at least one byte                                                   |
//! | `op-heap-window-no-wrap`  | `offset + size` (or `offset + PTR.width`) fits in `u32` for the ops listed below                 | any variant tag may be selected at runtime                                              |
//! | `op-deep-copy-no-wrap`    | `DeepCopyHeapPtrs`: `base + off` fits in `u32` for every `off` in `offsets`                      |                                                                                         |
//! | `op-enum-field-skips-tag` | every `Some(offset)` in enum field read/write/borrow tables has `offset >= ENUM_DATA_OFFSET` (8) | offsets include the tag                                                                 |
//! | `op-jump-in-code`         | every jump `target < code_len`                                                                   |                                                                                         |
//! | `op-dests-disjoint`       | all nonempty operand ranges with access `Write` or `ReadWrite` are pairwise disjoint             | a read/write operand contributes one destination; source/destination overlap is allowed |
//! | `op-borrow-in-data`       | `SlotBorrow`: `local < data_size`                                                                | the op carries no width, so only the base can be checked                                |
//!
//! - `op-copy-width-nonzero`, `size`: `Move`, `ReadRef`, `WriteRef`, `ReadRefOffset`,
//!   `WriteRefOffset`, `HeapReadOffset`, `HeapWriteOffset`, `HeapMoveFrom`,
//!   `HeapMoveTo`, `EnumReadVariantFieldByTag`, `EnumWriteVariantFieldByTag`.
//!   `elem_size`: `VecPushBack`, `VecPopBack`, `VecLoadElem`, `VecStoreElem`,
//!   `VecSwap`, `VecBorrow`, `VecPack`, `VecUnpack`.
//! - `op-heap-window-no-wrap`, `offset + size`: `HeapMoveFrom`, `HeapMoveTo`,
//!   `HeapReadOffset`, `HeapWriteOffset`, `ReadRefOffset`, `WriteRefOffset`, and
//!   every `Some(offset)` in the tables of `EnumReadVariantFieldByTag` and
//!   `EnumWriteVariantFieldByTag`. `offset + PTR.width`: `HeapMoveFrom8`,
//!   `HeapMoveTo8`, `HeapMoveToImm8`.
//! - `op-dests-disjoint` uses the operand schema for every op, including
//!   `VecUnpack.dsts` and the read/write pointer slots of `DeepCopyHeapPtrs`.
//!   Heap destinations reached through runtime pointers and internal GC stores
//!   are not included.
//!
//! ## Descriptors
//!
//! | Id                             | Condition                                                                                                                                                    | Rationale                                                |
//! |--------------------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------|----------------------------------------------------------|
//! | `desc-heap-new-struct-or-enum` | `HeapNew`: `desc(descriptor_id)` exists and is `Struct` or `Enum`                                                                                            |                                                          |
//! | `desc-enum-new-variant-exists` | `EnumNew`: `desc(descriptor_id)` exists, is `Enum`, and `variant < len(variant_pointer_offsets)`                                                             |                                                          |
//! | `desc-vec-stride-matches`      | `VecPushBack`, `VecPack`: `desc(descriptor_id)` exists and is `Trivial`, or `Vector` with non-empty `elem_pointer_offsets` and `elem_size` equal to the op's | the GC strides a vector by the descriptor's element size |
//!
//! ## Calls
//!
//! For `CallNative`, where `abi` is the op's `NativeABI` (argument and return
//! slots, `total_frame_size`, `heap_ptr_offsets`, `required_descriptors`), and
//! for `CallByPtr` or `CallByPtrExempt` to `callee`:
//!
//! | Id                         | Condition                                                                                                                                                        | Rationale                                                    |
//! |----------------------------|------------------------------------------------------------------------------------------------------------------------------------------------------------------|--------------------------------------------------------------|
//! | `native-frame-fits`        | `frame_size + abi.total_frame_size <= ext_size`                                                                                                                  |                                                              |
//! | `native-ptr-slots-in-args` | every `offset` in `abi.heap_ptr_offsets` has `offset + PTR.width <= abi.total_frame_size`, `offset mod PTR.align = 0`, and lies inside an argument slot of `abi` | the GC reads them with aligned `read_ptr` at the native's fp |
//! | `native-descriptors-exist` | every `id` in `abi.required_descriptors` has `desc(id)`                                                                                                          |                                                              |
//! | `call-callee-fits`         | `callee.param_size <= ext_size - frame_size` and every slot in `callee.rets` has `end <= ext_size - frame_size`                                                  | arguments and results pass through `Callee`                  |
//!
//! `call-callee-fits` relies on the callee having passed its own checks.
//!
//! ## Closures
//!
//! For `PackClosure` with `mask`, `captured_desc`
//! (`captured_data_descriptor_id`), `captured_layout` (`captured_layout_id`),
//! `values_size` and `captured`, and for `CallClosure` with `closure_src` and
//! `provided_args`:
//!
//! | Id                                    | Condition                                                                                                                                                | Rationale                                                                                       |
//! |---------------------------------------|----------------------------------------------------------------------------------------------------------------------------------------------------------|-------------------------------------------------------------------------------------------------|
//! | `closure-desc-iff-captures`           | `captured_desc` is `Some` iff `captured` is non-empty                                                                                                    |                                                                                                 |
//! | `closure-desc-kind`                   | if `captured_desc = Some(id)`, `desc(id)` exists and is `Trivial` or `CapturedData`                                                                      |                                                                                                 |
//! | `closure-desc-ptrs-in-values`         | if `desc(id)` is `CapturedData {{ pointer_offsets }}`, every `offset` in it has `offset + PTR.width <= values_size`                                      | these descriptors are shared across closures of different sizes                                 |
//! | `closure-captured-slots-well-formed`  | every slot in `captured` is well-formed                                                                                                                  | its alignment drives `align_up`, undefined for 0 or non-powers of two                           |
//! | `closure-captured-count-matches-mask` | `len(captured) = popcount(mask)`                                                                                                                         |                                                                                                 |
//! | `closure-mask-fits-callee`            | if `func_ref = Resolved(callee)`: `len(callee.params) <= u64::BITS` and `mask >> len(callee.params) = 0`                                                 |                                                                                                 |
//! | `closure-captured-match-params`       | if `func_ref = Resolved(callee)`: for the `k`-th set bit `i` of `mask`, `captured[k]` and `callee.params[i]` have the same `width` and `align`           | a captured value is written with its own width and alignment and read back with the parameter's |
//! | `closure-values-size-packed`          | `values_size` equals the size of `pack` over the `(width, align)` of `captured`                                                                          | the frame offsets the captures are read from play no part                                       |
//! | `closure-layout-iff-captures`         | `captured_layout` is `Some` iff `captured` is non-empty                                                                                                  | the captured-data object records the layout of its values                                       |
//! | `closure-layout-struct-over-captures` | if `captured_layout = Some(id)`: the layout `id` exists, is a struct, and has `len(captured)` fields                                                     |                                                                                                 |
//! | `closure-layout-matches-values`       | the layout's size equals `values_size`; field `k` has the offset of slot `k` of that `pack`, and its layout has the `width` and `align` of `captured[k]` | serialization and equality read the captures through this layout                                |
//! | `closure-layout-ptrs-traced`          | the layout's pointer offsets equal those of the `captured_desc` descriptor, or are empty when it is `Trivial`                                                | a pointer the GC misses dangles after a collection                                              |
//! | `closure-layout-matches-param-types`  | if `func_ref = Resolved(callee)`: for the `k`-th set bit `i` of `mask`, field `k` has the layout id of `callee.param_tys[i]`                             |                                                                                                 |
//! | `closure-args-well-formed`            | every slot in `provided_args` is well-formed                                                                                                             |                                                                                                 |
//! | `closure-args-in-data`                | every slot in `provided_args` has `end <= data_size`                                                                                                     | interleaved callee writes must not clobber later sources                                        |
//! | `closure-ptr-in-data`                 | `closure_src + PTR.width <= data_size`                                                                                                                   | the pointer is re-read from its root slot after the callee is resolved                          |
//!
//! With `func_ref = Unresolved(_)` the callee is not known here. At call time
//! the runtime checks `closure-mask-fits-callee` and the total size of the
//! captured values against the resolved callee; `closure-captured-match-params`
//! and `closure-layout-matches-param-types` are not checked.
//!
//! # Out of scope
//!
//! Not checked statically, because they depend on runtime data or dataflow:
//!
//! - the extent of a `SlotBorrow`;
//! - heap offsets against the pointee's size, for ops that carry only a
//!   pointer;
//! - `elem_size` against a vector's real stride;
//! - enum offset tables against the pointee's variant count;
//! - whether a GC layout slot holds a pointer at a given pc, or whether
//!   `base` within `[0, param_size)` matches the pointer positions of
//!   `param_tys` (that walk lives in the specializer and is what derives
//!   `base`, so re-running it here would check the specializer against itself);
//! - for a closure over an unresolved function, each captured value against
//!   the callee's parameter (`closure-captured-match-params`,
//!   `closure-layout-matches-param-types`);
//! - write-before-read of slots.
//!
//! Descriptor contents are validated by `ObjectDescriptor`'s constructors at
//! publish time. Branch gas fields are TODO(metering).
use crate::{
    align::{is_valid_align, MAX_ALIGN},
    native::NativeABI,
    types::{view_type, view_type_list, InternedType, Type, PTR_SLOT},
    ClosureFuncRef, CodeOffset, ConstantPoolProvider, DescriptorId, DescriptorProvider,
    FrameOffset, Function, LayoutKind, LayoutProvider, MicroOp, ObjectDescriptorInner, OperandKind,
    OperandLayoutError, PackClosureOp, SizedSlot, CLOSURE_DESCRIPTOR_ID, ENUM_DATA_OFFSET,
    FRAME_METADATA_SIZE,
};
use smallvec::SmallVec;
use std::{fmt, ops::Range};

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct WellFormednessError {
    pub func_name: String,
    pub pc: Option<usize>,
    pub message: String,
}

impl fmt::Display for WellFormednessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pc {
            Some(pc) => write!(f, "'{}', pc {}: {}", self.func_name, pc, self.message),
            None => write!(f, "'{}': {}", self.func_name, self.message),
        }
    }
}

/// Records a well-formedness error at `pc` (a `usize`, an `Option<usize>`, or
/// `None` for function-level errors) with a formatted message.
macro_rules! fail {
    ($self:ident, $pc:expr, $($arg:tt)*) => {
        $self.err($pc, format!($($arg)*))
    };
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Validate a single function against the providers. Returns an empty `Vec`
/// on success.
///
/// Every function pointer in `func` must point to a live `Function` for the
/// duration of the call: the target of each `CallByPtr` and `CallByPtrExempt`,
/// and the resolved target of each `PackClosure`. The checker reads the
/// callee through it. The loader meets this by holding the execution guard,
/// which keeps the global context alive.
///
/// Complexity: O(N * log(N)) in the size of the function: its ops and their
/// operands, slot lists, and GC layouts.
pub fn check_function_well_formedness<P, C>(
    func: &Function,
    provider: &P,
    constants: &C,
) -> Vec<WellFormednessError>
where
    P: DescriptorProvider + LayoutProvider + ?Sized,
    C: ConstantPoolProvider + ?Sized,
{
    let mut errors = Vec::new();
    FunctionChecker {
        func,
        provider,
        constants,
        errors: &mut errors,
    }
    .run();
    errors
}

/// Panics with the checker's findings unless `function` is well-formed. Has
/// the precondition of [`check_function_well_formedness`] on the function
/// pointers in `function`.
///
/// Complexity: O(N * log(N)) in the size of the function, as
/// [`check_function_well_formedness`].
pub fn assert_function_well_formed<P, C>(function: &Function, provider: &P, constants: &C)
where
    P: DescriptorProvider + LayoutProvider + ?Sized,
    C: ConstantPoolProvider + ?Sized,
{
    let errors = check_function_well_formedness(function, provider, constants);
    assert!(
        errors.is_empty(),
        "well-formedness check failed:\n{}",
        errors
            .iter()
            .map(|e| format!("  {}", e))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// ---------------------------------------------------------------------------
// Per-function checker
// ---------------------------------------------------------------------------

struct FunctionChecker<'a, P: ?Sized, C: ?Sized> {
    func: &'a Function,
    provider: &'a P,
    constants: &'a C,
    errors: &'a mut Vec<WellFormednessError>,
}

impl<'a, P, C> FunctionChecker<'a, P, C>
where
    P: DescriptorProvider + LayoutProvider + ?Sized,
    C: ConstantPoolProvider + ?Sized,
{
    /// Runs every check and records each violation.
    ///
    /// Complexity: O(N * log(N)) in the size of the function: every operand is
    /// checked against the sorted GC layouts.
    fn run(&mut self) {
        let code = self.func.code.ops();
        // [code-nonempty]
        if code.is_empty() {
            self.err(None, "code must be non-empty");
        }
        // [code-last-op-no-fallthrough]
        if code.last().is_some_and(MicroOp::falls_through) {
            self.err(
                Some(code.len() - 1),
                "last op must not fall through to the next pc",
            );
        }

        self.check_frame_geometry();
        self.check_param_and_return_slots();
        self.check_gc_layouts();

        // [code-origins-match]
        let origins = self.func.code.origins();
        if !origins.is_empty() && origins.len() != code.len() {
            fail!(
                self,
                None,
                "number of origins ({}) must be zero or equal number of micro-ops ({})",
                origins.len(),
                code.len()
            );
        }

        // Operand accesses through the schema, then the op-specific checks.
        for (pc, instr) in code.iter().enumerate() {
            let safe_point = self
                .func
                .safe_point_layout_at(pc)
                .map(|layout| layout.heap_ptr_offsets.as_slice());
            let mut destinations = SmallVec::<[Range<u64>; 1]>::new();
            instr.for_each_frame_operand(&mut |off, kind, access| {
                if let Some(width) = self.check_frame_operand(Some(pc), safe_point, off, kind) {
                    if access.writes() && width != 0 {
                        destinations.push(off.0 as u64..off.0 as u64 + width as u64);
                    }
                }
            });
            self.check_disjoint_destinations(pc, &mut destinations);
            self.check_instruction(pc, instr);
        }
    }

    // -----------------------------------------------------------------------
    // Function-level checks
    // -----------------------------------------------------------------------

    fn check_frame_geometry(&mut self) {
        let func = self.func;
        // [frame-holds-metadata]
        if func.frame_size() > func.extended_frame_size {
            fail!(self, None, "extended_frame_size ({}) must be >= frame_size() (param_and_local_sizes_sum {} + FRAME_METADATA_SIZE {} = {})", func.extended_frame_size, func.param_and_local_sizes_sum, FRAME_METADATA_SIZE, func.frame_size());
        }
        // [frame-param-region-in-data]
        if func.param_region_size > func.param_and_local_sizes_sum {
            fail!(
                self,
                None,
                "param_region_size ({}) must be <= param_and_local_sizes_sum ({})",
                func.param_region_size,
                func.param_and_local_sizes_sum
            );
        }
        // [frame-metadata-aligned]
        if !func.param_and_local_sizes_sum.is_multiple_of(MAX_ALIGN) {
            fail!(
                self,
                None,
                "param_and_local_sizes_sum ({}) must be {}-byte aligned",
                func.param_and_local_sizes_sum,
                MAX_ALIGN
            );
        }
        // [frame-callee-fp-aligned]
        if !func.frame_size().is_multiple_of(MAX_ALIGN) {
            fail!(
                self,
                None,
                "frame_size() ({}) must be {}-byte aligned so the callee fp is aligned",
                func.frame_size(),
                MAX_ALIGN
            );
        }
    }

    fn check_param_and_return_slots(&mut self) {
        let func = self.func;
        let param_end = self.check_packed_slots(
            "param",
            &func.param_slots,
            &func.param_tys,
            "param_region_size",
            func.param_region_size,
        );
        // [param-region-exact]
        if let Some(end) = param_end {
            if end as usize != func.param_region_size {
                fail!(
                    self,
                    None,
                    "param_region_size ({}) must equal the packed parameter size ({end})",
                    func.param_region_size
                );
            }
        }
        self.check_packed_slots(
            "return",
            &func.return_slots,
            view_type_list(func.return_tys),
            "param_and_local_sizes_sum",
            func.param_and_local_sizes_sum,
        );
    }

    /// Checks `slots` against `pack(tys)`. Parameters and returns are checked
    /// independently because they reuse storage. Returns the size of the
    /// `pack`, if it is defined.
    fn check_packed_slots(
        &mut self,
        kind: &str,
        slots: &[SizedSlot],
        tys: &[InternedType],
        region_name: &str,
        region_end: usize,
    ) -> Option<u32> {
        // [param-one-slot-per-type, ret-one-slot-per-type]
        if slots.len() != tys.len() {
            fail!(
                self,
                None,
                "number of {kind} slots ({}) must equal number of {kind} types ({})",
                slots.len(),
                tys.len()
            );
        }
        for (i, slot) in slots.iter().enumerate() {
            self.check_sized_slot(None, format_args!("{kind} slot {i}"), slot);
            let end = slot.end();
            // [param-slots-in-param-region, ret-slots-in-data]
            if end > region_end {
                fail!(
                    self,
                    None,
                    "{kind} slot [{}, {end}) exceeds {region_name} ({region_end})",
                    slot.offset.0
                );
            }
        }
        // [param-slots-follow-convention, ret-slots-follow-convention]
        let mut cursor = Some(0);
        for (i, &ty) in tys.iter().enumerate() {
            let Some((size, align)) = self.provider.size_and_align(ty) else {
                fail!(
                    self,
                    None,
                    "{kind} type {i} has no known size and alignment"
                );
                cursor = None;
                continue;
            };
            if let Some(slot) = slots.get(i) {
                if (slot.size, slot.align) != (size, align) {
                    fail!(
                        self,
                        None,
                        "{kind} slot {i}: size/alignment ({}, {}) != type layout ({size}, {align})",
                        slot.size,
                        slot.align
                    );
                }
            }
            let Some(start) = cursor else { continue };
            match checked_packed_slot(start, size, align) {
                Some((offset, end)) => {
                    if let Some(slot) = slots.get(i) {
                        if slot.offset.0 != offset {
                            fail!(
                                self,
                                None,
                                "{kind} slot {i}: offset {} != packed offset {offset}",
                                slot.offset.0
                            );
                        }
                    }
                    cursor = Some(end);
                },
                None => {
                    fail!(self, None, "{kind} type {i} has an invalid size/alignment or its packed slot exceeds u32");
                    cursor = None;
                },
            }
        }
        // [param-region-exact, ret-slots-in-data]
        if let Some(end) = cursor {
            if end as usize > region_end {
                fail!(
                    self,
                    None,
                    "packed {kind} size {end} exceeds {region_name} ({region_end})"
                );
            }
        }
        cursor
    }

    /// Slot well-formedness.
    // [param-slots-well-formed, ret-slots-well-formed, closure-captured-slots-well-formed,
    //  closure-args-well-formed]
    fn check_sized_slot(&mut self, pc: Option<usize>, what: fmt::Arguments<'_>, slot: &SizedSlot) {
        if slot.size == 0 {
            fail!(self, pc, "{what}: size must be > 0");
        }
        if !is_valid_align(slot.align as usize) {
            fail!(
                self,
                pc,
                "{what}: align {} must be a power of two in [1, {}]",
                slot.align,
                MAX_ALIGN
            );
        } else if !slot.offset.0.is_multiple_of(slot.align) {
            fail!(
                self,
                pc,
                "{what}: offset {} is not {}-byte aligned",
                slot.offset.0,
                slot.align
            );
        }
    }

    /// Complexity: O(N * log(N)) in the number of layout slots: each safe-point
    /// slot is one binary search into `base`.
    fn check_gc_layouts(&mut self) {
        let code = self.func.code.ops();
        let base_offsets = &self.func.frame_layout.heap_ptr_offsets;
        let safe_points = self.func.safe_point_layouts.entries();

        // [gc-base-slots-valid, gc-base-sorted]
        self.check_pointer_offsets(None, base_offsets);

        // [gc-base-initialized-at-entry]
        for off in base_offsets {
            if (off.0 as usize) < self.func.param_region_size {
                if !range_inside_slot(off.0, PTR_SLOT.0, &self.func.param_slots, |slot| {
                    (slot.offset.0, slot.size)
                }) {
                    fail!(
                        self,
                        None,
                        "frame_layout pointer slot {} is not inside one parameter slot",
                        off.0
                    );
                }
            } else if !self.func.zero_frame {
                fail!(self, None, "frame_layout names pointer slot {} beyond param_region_size ({}) but zero_frame is false", off.0, self.func.param_region_size);
            }
        }
        // [gc-safe-points-sorted]
        if let Some(w) = safe_points
            .windows(2)
            .find(|w| w[0].code_offset.0 >= w[1].code_offset.0)
        {
            fail!(
                self,
                None,
                "safe_point_layouts: entries not strictly sorted (code_offset {} >= {})",
                w[0].code_offset.0,
                w[1].code_offset.0
            );
        }

        for entry in safe_points {
            let co = entry.code_offset.0 as usize;
            // [gc-safe-points-at-allocating-ops]
            match code.get(co) {
                None => fail!(self, None, "safe_point_layouts: code_offset {co} out of bounds (code length {})", code.len()),
                Some(op) if !op.is_allocating() => fail!(self, co, "safe_point_layouts: code_offset {co} is not at an allocating op; top-frame-only contract — see `SafePointEntry`"),
                Some(_) => {},
            }
            let sp_offsets = &entry.layout.heap_ptr_offsets;
            // [gc-safe-point-slots-valid]
            self.check_pointer_offsets(Some(co), sp_offsets);
            // [gc-safe-points-disjoint-from-base]
            //
            // `base` is strictly increasing (`gc-base-sorted`), so each safe-point offset is
            // one binary search. If `base` is unsorted that is already
            // reported, and a duplicate missed here is moot.
            for sp in sp_offsets {
                if base_offsets.binary_search_by_key(&sp.0, |b| b.0).is_ok() {
                    fail!(
                        self,
                        co,
                        "safe_point_layouts: offset {} duplicates frame_layout",
                        sp.0
                    );
                }
            }
        }
    }

    /// Pointer offsets the GC reads with aligned `read_ptr`: each an in-frame,
    /// aligned pointer slot; the list strictly increasing.
    // [gc-base-slots-valid, gc-base-sorted, gc-safe-point-slots-valid]
    fn check_pointer_offsets(&mut self, pc: Option<usize>, offsets: &[FrameOffset]) {
        for &off in offsets {
            self.check_frame_operand(pc, None, off, OperandKind::Ptr);
        }
        if let Some(w) = offsets.windows(2).find(|w| w[0].0 >= w[1].0) {
            fail!(
                self,
                pc,
                "pointer_offsets not strictly sorted ({} >= {})",
                w[0].0,
                w[1].0
            );
        }
    }

    // -----------------------------------------------------------------------
    // Per-instruction checks beyond the operand schema
    // -----------------------------------------------------------------------

    /// Op-specific checks beyond the operand schema.
    ///
    /// Complexity: O(N) in the op's immediate lists, except native argument
    /// containment, which uses binary search.
    fn check_instruction(&mut self, pc: usize, instr: &MicroOp) {
        use MicroOp::*;
        // [operand-compared-type-has-layout, operand-compared-type-not-reference]
        if let Some(ty) = instr.compared_type() {
            self.check_value_type(pc, ty);
        }
        match *instr {
            // Fully described by the operand schema, or by the check above.
            StoreImm1 { .. }
            | StoreImm2 { .. }
            | StoreImm4 { .. }
            | StoreImm8 { .. }
            | StoreImm16 { .. }
            | StoreImm32 { .. }
            | Move8 { .. }
            | StoreRandomU64 { .. }
            | AddU64 { .. }
            | SubU64 { .. }
            | MulU64 { .. }
            | DivU64 { .. }
            | ModU64 { .. }
            | BitAndU64 { .. }
            | BitOrU64 { .. }
            | BitXorU64 { .. }
            | ShlU64 { .. }
            | ShrU64 { .. }
            | AddU64Imm { .. }
            | SubU64Imm { .. }
            | RSubU64Imm { .. }
            | MulU64Imm { .. }
            | IntAdd(_)
            | IntSub(_)
            | IntMul(_)
            | IntDiv(_)
            | IntMod(_)
            | IntCast(_)
            | IntCmp(_)
            | ValueCmp(_)
            | ValueRefCmp(_)
            | BoolNot { .. }
            | BoolAnd { .. }
            | BoolOr { .. }
            | CallByName { .. }
            | CallByNameExempt { .. }
            | Return
            | Abort { .. }
            | AbortMsg { .. }
            | VecNew { .. }
            | VecLen { .. }
            | StoreImmVec { .. }
            | HeapBorrow { .. }
            | DeriveRefOffsetImm { .. }
            | Exists { .. }
            | BorrowGlobal { .. }
            | BorrowGlobalMut { .. }
            | MoveFrom { .. }
            | MoveTo { .. }
            | ForceGC
            | EnumTestTag { .. }
            | EnumCheckVariant { .. } => {},

            // [op-imm-divisor-nonzero]
            DivU64Imm { imm, .. } | ModU64Imm { imm, .. } if imm == 0 => {
                self.err(pc, "division by zero (imm)");
            },
            DivU64Imm { .. } | ModU64Imm { .. } => {},
            // [op-imm-shift-in-range]
            ShlU64Imm { imm, .. } | ShrU64Imm { imm, .. } if imm >= 64 => {
                fail!(self, pc, "shift amount {imm} exceeds 63 (imm)");
            },
            ShlU64Imm { .. } | ShrU64Imm { .. } => {},

            // [op-bitwise-unsigned]
            IntBitAnd(ref op) | IntBitOr(ref op) | IntBitXor(ref op) if op.rhs.is_signed() => {
                self.err(pc, "bitwise on signed type");
            },
            IntBitAnd(_) | IntBitOr(_) | IntBitXor(_) => {},
            // [op-shift-unsigned]
            IntShl(op) | IntShr(op) if op.ty.is_signed() => {
                self.err(pc, "shift on signed type");
            },
            IntShl(_) | IntShr(_) => {},
            // [op-negate-signed]
            IntNegate(op) if !op.ty.is_signed() => {
                self.err(pc, "negate on unsigned type");
            },
            IntNegate(_) => {},

            // [op-copy-width-nonzero]
            Move { size, .. } => self.check_nonzero_size(pc, size),

            // [op-borrow-in-data]
            SlotBorrow { local, .. } if local.0 as usize >= self.func.param_and_local_sizes_sum => {
                fail!(
                    self,
                    pc,
                    "SlotBorrow local {} is outside the data region [0, {})",
                    local.0,
                    self.func.param_and_local_sizes_sum
                );
            },
            SlotBorrow { .. } => {},

            // [op-jump-in-code]
            Jump { target, .. }
            | JumpNotZeroU64 { target, .. }
            | JumpNotZeroByte { target, .. }
            | JumpZeroByte { target, .. }
            | JumpGreaterEqualU64Imm { target, .. }
            | JumpLessU64Imm { target, .. }
            | JumpGreaterU64Imm { target, .. }
            | JumpLessEqualU64Imm { target, .. }
            | JumpLessU64 { target, .. }
            | JumpGreaterEqualU64 { target, .. }
            | JumpNotEqualU64 { target, .. } => self.check_jump(pc, target),
            JumpIntCmp(ref op) => self.check_jump(pc, op.target),
            JumpValueCmp(ref op) => self.check_jump(pc, op.target),
            JumpValueRefCmp(ref op) => self.check_jump(pc, op.target),

            // [call-callee-fits]
            CallByPtr { ref ptr } | CallByPtrExempt { ref ptr } => {
                // SAFETY: live per the precondition of
                // `check_function_well_formedness`.
                let callee = unsafe { ptr.as_ref_unchecked() };
                self.check_direct_callee(pc, callee);
            },
            // [native-frame-fits, native-ptr-slots-in-args, native-descriptors-exist]
            CallNative { ref abi, .. } => self.check_native_abi(pc, abi),

            // [op-copy-width-nonzero, op-heap-window-no-wrap]
            HeapMoveFrom8 { offset, .. }
            | HeapMoveTo8 { offset, .. }
            | HeapMoveToImm8 { offset, .. } => {
                self.check_offset_size(pc, offset, PTR_SLOT.0);
            },
            HeapMoveFrom { offset, size, .. }
            | HeapMoveTo { offset, size, .. }
            | HeapReadOffset { offset, size, .. }
            | HeapWriteOffset { offset, size, .. }
            | ReadRefOffset { offset, size, .. }
            | WriteRefOffset { offset, size, .. } => {
                self.check_nonzero_size(pc, size);
                self.check_offset_size(pc, offset, size);
            },
            ReadRef { size, .. } | WriteRef { size, .. } => self.check_nonzero_size(pc, size),
            EnumReadVariantFieldByTag {
                ref offsets, size, ..
            }
            | EnumWriteVariantFieldByTag {
                ref offsets, size, ..
            } => {
                self.check_nonzero_size(pc, size);
                for &offset in offsets.iter().flatten() {
                    self.check_enum_field_offset(pc, offset);
                    self.check_offset_size(pc, offset, size);
                }
            },
            EnumBorrowVariantFieldByTag { ref offsets, .. } => {
                for &offset in offsets.iter().flatten() {
                    self.check_enum_field_offset(pc, offset);
                }
            },
            // [op-deep-copy-no-wrap]
            //
            // The schema reports the saturated slot; this reports the overflow
            // itself.
            DeepCopyHeapPtrs { base, ref offsets } => {
                for &off in offsets
                    .iter()
                    .filter(|&&off| base.0.checked_add(off).is_none())
                {
                    fail!(
                        self,
                        pc,
                        "DeepCopyHeapPtrs: base {} + offset {off} overflows u32",
                        base.0
                    );
                }
            },

            // [op-copy-width-nonzero, desc-vec-stride-matches]
            VecPushBack {
                elem_size,
                descriptor_id,
                ..
            } => {
                self.check_nonzero_size(pc, elem_size);
                self.check_vector_descriptor(pc, "VecPushBack", descriptor_id, elem_size);
            },
            VecPopBack { elem_size, .. }
            | VecLoadElem { elem_size, .. }
            | VecStoreElem { elem_size, .. }
            | VecSwap { elem_size, .. }
            | VecBorrow { elem_size, .. } => self.check_nonzero_size(pc, elem_size),
            VecPack(ref op) => {
                self.check_nonzero_size(pc, op.elem_size);
                self.check_vector_descriptor(pc, "VecPack", op.descriptor_id, op.elem_size);
            },
            VecUnpack(ref op) => self.check_nonzero_size(pc, op.elem_size),

            // [desc-heap-new-struct-or-enum]
            HeapNew { descriptor_id, .. } => {
                if let Some(inner) = self.descriptor_or_report(pc, "HeapNew", descriptor_id) {
                    if !matches!(
                        inner,
                        ObjectDescriptorInner::Struct { .. } | ObjectDescriptorInner::Enum { .. }
                    ) {
                        fail!(
                            self,
                            pc,
                            "HeapNew: descriptor_id {descriptor_id} is not a Struct or Enum"
                        );
                    }
                }
            },
            // [desc-enum-new-variant-exists]
            EnumNew {
                descriptor_id,
                variant,
                ..
            } => match self.descriptor_or_report(pc, "EnumNew", descriptor_id) {
                Some(ObjectDescriptorInner::Enum {
                    variant_pointer_offsets,
                    ..
                }) => {
                    let variant_count = variant_pointer_offsets.len();
                    if variant as usize >= variant_count {
                        fail!(self, pc, "EnumNew: tag {variant} out of range (descriptor {descriptor_id} has {variant_count} variants)");
                    }
                },
                Some(_) => fail!(
                    self,
                    pc,
                    "EnumNew: descriptor_id {descriptor_id} is not an Enum"
                ),
                None => {},
            },
            PackClosure(ref op) => self.check_pack_closure(pc, op),
            // [closure-args-well-formed, closure-args-in-data, closure-ptr-in-data]
            CallClosure(ref op) => {
                let closure_end = op.closure_src.0 as u64 + PTR_SLOT.0 as u64;
                if closure_end > self.func.param_and_local_sizes_sum as u64 {
                    fail!(
                        self,
                        pc,
                        "CallClosure: closure pointer ends at {closure_end}, beyond data region ({})",
                        self.func.param_and_local_sizes_sum
                    );
                }
                for (i, slot) in op.provided_args.iter().enumerate() {
                    self.check_sized_slot(
                        Some(pc),
                        format_args!("CallClosure: provided_args[{i}]"),
                        slot,
                    );
                    if slot.end() > self.func.param_and_local_sizes_sum {
                        fail!(
                            self,
                            pc,
                            "CallClosure: provided_args[{i}] ends at {}, beyond data region ({})",
                            slot.end(),
                            self.func.param_and_local_sizes_sum
                        );
                    }
                }
            },
        }
    }

    fn check_pack_closure(&mut self, pc: usize, op: &PackClosureOp) {
        // The closure object uses the implicit reserved `CLOSURE_DESCRIPTOR_ID`
        // (no per-op field); every provider installs `Closure` there.
        debug_assert!(
            matches!(
                self.provider
                    .descriptor(CLOSURE_DESCRIPTOR_ID)
                    .map(|d| d.inner()),
                Some(ObjectDescriptorInner::Closure)
            ),
            "reserved descriptor[{}] must be Closure",
            CLOSURE_DESCRIPTOR_ID
        );
        // [closure-desc-iff-captures, closure-desc-kind, closure-desc-ptrs-in-values]
        match (op.captured_data_descriptor_id, op.captured.is_empty()) {
            (None, true) => {},
            (Some(id), false) => match self.descriptor_or_report(pc, "PackClosure", id) {
                Some(ObjectDescriptorInner::Trivial) | None => {},
                Some(ObjectDescriptorInner::CapturedData { pointer_offsets }) => {
                    // The constructor keeps `pointer_offsets` strictly
                    // increasing, so the last one bounds them all: O(1) per
                    // op regardless of the descriptor's size.
                    if let Some(&off) = pointer_offsets
                        .last()
                        .filter(|&&off| off as u64 + PTR_SLOT.0 as u64 > op.values_size as u64)
                    {
                        fail!(self, pc, "PackClosure: captured_data pointer offset {off} out of bounds of values_size {}", op.values_size);
                    }
                },
                Some(_) => fail!(
                    self,
                    pc,
                    "PackClosure: descriptor_id {id} is not a Trivial or CapturedData"
                ),
            },
            (Some(id), true) => fail!(
                self,
                pc,
                "PackClosure: captured_data_descriptor_id {id} provided but no captures"
            ),
            (None, false) => self.err(
                Some(pc),
                "PackClosure: captured non-empty but captured_data_descriptor_id is None",
            ),
        }
        let mut all_valid = true;
        // [closure-captured-slots-well-formed]
        for (i, slot) in op.captured.iter().enumerate() {
            self.check_sized_slot(Some(pc), format_args!("PackClosure: captured[{i}]"), slot);
            all_valid &= slot.size > 0 && is_valid_align(slot.align as usize);
        }
        let captured_count = op.mask.count_ones() as usize;
        // [closure-captured-count-matches-mask]
        if op.captured.len() != captured_count {
            fail!(self, pc, "PackClosure: captured list length {} does not match mask captured count {captured_count}", op.captured.len());
        }
        match &op.func_ref {
            ClosureFuncRef::Resolved(func_ptr) => {
                // SAFETY: live per the precondition of
                // `check_function_well_formedness`.
                let callee = unsafe { func_ptr.as_ref_unchecked() };
                let param_count = callee.param_slots.len();
                // [closure-mask-fits-callee]
                if param_count > u64::BITS as usize {
                    fail!(self, pc, "PackClosure: callee has {param_count} params, exceeds 64-bit mask capacity");
                } else if op
                    .mask
                    .checked_shr(param_count as u32)
                    .is_some_and(|m| m != 0)
                {
                    fail!(self, pc, "PackClosure: mask 0x{:x} sets bits beyond callee param count {param_count}", op.mask);
                }
                // The captured list is in mask-bit-set order through the param
                // list. Bounded to the 64 parameters a mask can address; more is
                // already a `closure-mask-fits-callee` error.
                let captured_params = callee
                    .param_slots
                    .iter()
                    .take(u64::BITS as usize)
                    .enumerate()
                    .filter(|(i, _)| (op.mask >> i) & 1 != 0);
                // [closure-captured-match-params]
                for (k, ((i, param_slot), slot)) in captured_params.zip(&op.captured).enumerate() {
                    if slot.size != param_slot.size {
                        fail!(
                            self,
                            pc,
                            "PackClosure: captured[{k}].size {} != callee param_slots[{i}].size {}",
                            slot.size,
                            param_slot.size
                        );
                    }
                    if slot.align != param_slot.align {
                        fail!(self, pc, "PackClosure: captured[{k}].align {} != callee param_slots[{i}].align {}", slot.align, param_slot.align);
                    }
                }
            },
            // Symbolic target: the callee is not known here. See the note under
            // the closure checks in the module doc.
            ClosureFuncRef::Unresolved(_) => {},
        }
        // [closure-values-size-packed]
        //
        // Skipped when a captured size/alignment is invalid (already reported),
        // since the layout is then undefined.
        if all_valid {
            let expected = op.captured.iter().try_fold(0, |cursor, slot| {
                checked_packed_slot(cursor, slot.size, slot.align).map(|(_, end)| end)
            });
            let Some(expected) = expected else {
                return self.err(pc, "PackClosure: captured layout size exceeds u32");
            };
            if op.values_size != expected {
                fail!(
                    self,
                    pc,
                    "PackClosure: values_size {} != captured layout size {expected}",
                    op.values_size
                );
            }
        }
        // [closure-layout-iff-captures]
        if op.captured_layout_id.is_some() == op.captured.is_empty() {
            fail!(
                self,
                pc,
                "PackClosure: captured_layout_id {:?} does not match {} captures",
                op.captured_layout_id,
                op.captured.len()
            );
        }
        self.check_captured_layout(pc, op, all_valid);
    }

    /// Checks the captured-values layout against the values region
    /// `PackClosure` writes, the captured-data descriptor, and a resolved
    /// callee's parameter types. `slots_valid` is whether every captured slot
    /// has a valid size and alignment, so that packed offsets are defined.
    ///
    /// Complexity: linear in the captures and in the layout's pointer offsets.
    fn check_captured_layout(&mut self, pc: usize, op: &PackClosureOp, slots_valid: bool) {
        // Whether a layout must be present is checked by the caller.
        let Some(id) = op.captured_layout_id else {
            return;
        };
        // [closure-layout-struct-over-captures]
        let Some(layout) = self.provider.layout(id) else {
            return fail!(self, pc, "PackClosure: unknown captured_layout_id {id:?}");
        };
        let LayoutKind::Struct { fields } = &layout.kind else {
            return fail!(
                self,
                pc,
                "PackClosure: captured_layout_id {id:?} is not a struct layout"
            );
        };
        if fields.len() != op.captured.len() {
            return fail!(
                self,
                pc,
                "PackClosure: captured layout has {} fields for {} captures",
                fields.len(),
                op.captured.len()
            );
        }
        // [closure-layout-matches-values]
        if layout.size != op.values_size {
            fail!(
                self,
                pc,
                "PackClosure: captured layout size {} != values_size {}",
                layout.size,
                op.values_size
            );
        }
        let mut cursor = Some(0);
        for (k, (field, slot)) in fields.iter().zip(&op.captured).enumerate() {
            // Packed offsets are undefined after an invalid slot or an
            // overflow, both already reported.
            let packed = cursor
                .filter(|_| slots_valid)
                .and_then(|cursor| checked_packed_slot(cursor, slot.size, slot.align));
            cursor = packed.map(|(_, end)| end);
            if let Some((offset, _)) = packed.filter(|&(offset, _)| offset != field.offset) {
                fail!(
                    self,
                    pc,
                    "PackClosure: captured layout field {k} at offset {} != packed offset {offset}",
                    field.offset
                );
            }
            match self.provider.layout(field.id) {
                Some(field_layout)
                    if field_layout.size == slot.size && field_layout.align == slot.align => {},
                Some(field_layout) => fail!(
                    self,
                    pc,
                    "PackClosure: captured layout field {k} is ({}, {}) but captured[{k}] is ({}, {})",
                    field_layout.size,
                    field_layout.align,
                    slot.size,
                    slot.align
                ),
                None => fail!(
                    self,
                    pc,
                    "PackClosure: captured layout field {k} has unknown layout {:?}",
                    field.id
                ),
            }
        }

        // [closure-layout-matches-param-types]
        if let ClosureFuncRef::Resolved(func_ptr) = &op.func_ref {
            // SAFETY: live per the precondition of
            // `check_function_well_formedness`.
            let callee = unsafe { func_ptr.as_ref_unchecked() };
            let captured_params = callee
                .param_tys
                .iter()
                .take(u64::BITS as usize)
                .enumerate()
                .filter(|&(i, _)| (op.mask >> i) & 1 != 0)
                .map(|(_, &ty)| ty);
            for (k, (field, ty)) in fields.iter().zip(captured_params).enumerate() {
                let param_layout = self.provider.layout_id(ty);
                if param_layout != Some(field.id) {
                    fail!(
                        self,
                        pc,
                        "PackClosure: captured layout field {k} is layout {:?} but the callee's parameter has {param_layout:?}",
                        field.id
                    );
                }
            }
        }

        // [closure-layout-ptrs-traced]
        let Some(expected) = self.provider.pointer_offsets(id) else {
            return fail!(
                self,
                pc,
                "PackClosure: captured layout {id:?} has no pointer offsets"
            );
        };
        let traced = match op
            .captured_data_descriptor_id
            .and_then(|desc_id| self.provider.descriptor(desc_id))
            .map(|desc| desc.inner())
        {
            Some(ObjectDescriptorInner::Trivial) => &[][..],
            Some(ObjectDescriptorInner::CapturedData { pointer_offsets }) => &pointer_offsets[..],
            // A missing or wrong-kind descriptor is reported by the
            // `closure-desc-*` checks.
            _ => return,
        };
        if expected != traced {
            fail!(
                self,
                pc,
                "PackClosure: captured layout pointer offsets {expected:?} != descriptor offsets {traced:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Frame access
    // -----------------------------------------------------------------------

    fn err(&mut self, pc: impl Into<Option<usize>>, msg: impl Into<String>) {
        self.errors.push(WellFormednessError {
            func_name: self.func.name().to_string(),
            pc: pc.into(),
            message: msg.into(),
        });
    }

    /// Checks one frame operand per the [`OperandKind`] schema and returns
    /// its width when known. `safe_point` is the layout at its pc, if any.
    ///
    /// Complexity: O(log(N)) in the number of GC pointer slots.
    fn check_frame_operand(
        &mut self,
        pc: Option<usize>,
        safe_point: Option<&[FrameOffset]>,
        offset: FrameOffset,
        kind: OperandKind,
    ) -> Option<u32> {
        // [operand-compared-type-has-layout, operand-constant-exists, operand-constant-has-layout]
        let (width, align) = match kind.width_and_align(self.provider, self.constants) {
            Ok(wa) => wa,
            Err(OperandLayoutError::NoLayout(_)) => {
                self.err(pc, "value comparison operand type has no published layout");
                return None;
            },
            Err(OperandLayoutError::NoConstant(idx)) => {
                fail!(
                    self,
                    pc,
                    "StoreImmVec: constant pool index {} out of range",
                    idx.0
                );
                return None;
            },
            Err(OperandLayoutError::ConstantHasNoLayout(idx)) => {
                fail!(
                    self,
                    pc,
                    "StoreImmVec: constant {} has no published layout",
                    idx.0
                );
                return None;
            },
        };
        self.check_access(pc, offset, width, align);
        // [operand-scalar-not-gc-root]
        if let Some(range) = kind.non_pointer_range(self.provider, self.constants) {
            self.check_not_pointer_slot(
                pc,
                safe_point,
                offset.0 as u64 + range.start as u64..offset.0 as u64 + range.end as u64,
            );
        }
        Some(width)
    }

    /// `range` does not intersect any pointer slot in
    /// `frame_layout` or in `safe_point`, the layout at the operand's pc.
    ///
    /// Complexity: O(log(N)) in the number of pointer slots: both lists are
    /// strictly increasing (`gc-base-sorted`, `gc-safe-point-slots-valid`), so
    /// each is one binary search.
    // [operand-scalar-not-gc-root]
    fn check_not_pointer_slot(
        &mut self,
        pc: Option<usize>,
        safe_point: Option<&[FrameOffset]>,
        range: Range<u64>,
    ) {
        let Range { start, end } = range;
        if start == end {
            return;
        }
        let ptr_width = PTR_SLOT.0 as u64;
        let overlapping = |slots: &[FrameOffset]| -> Option<u32> {
            // First pointer slot ending after `start`; it overlaps iff it
            // begins before `end`.
            let i = slots.partition_point(|b| b.0 as u64 + ptr_width <= start);
            slots.get(i).filter(|b| (b.0 as u64) < end).map(|b| b.0)
        };
        let base = &self.func.frame_layout.heap_ptr_offsets;
        if let Some(b) = overlapping(base) {
            fail!(
                self,
                pc,
                "access [{start}, {end}) aliases frame_layout pointer slot {b}"
            );
        }
        if let Some(b) = safe_point.and_then(overlapping) {
            fail!(
                self,
                pc,
                "access [{start}, {end}) aliases safe-point pointer slot {b}"
            );
        }
    }

    /// The access `(offset, size, align)` is valid.
    // [operand-access-valid]
    fn check_access(&mut self, pc: Option<usize>, offset: FrameOffset, size: u32, align: u32) {
        let offset = offset.0 as usize;
        let Some(end) = offset.checked_add(size as usize) else {
            return fail!(self, pc, "access at offset {offset} overflows");
        };
        if end > self.func.extended_frame_size {
            return fail!(
                self,
                pc,
                "access [{offset}, {end}) exceeds extended_frame_size {}",
                self.func.extended_frame_size
            );
        }
        let meta_start = self.func.param_and_local_sizes_sum;
        let meta_end = meta_start + FRAME_METADATA_SIZE;
        if offset < meta_end && meta_start < end {
            fail!(
                self,
                pc,
                "access [{offset}, {end}) overlaps metadata [{meta_start}, {meta_end})"
            );
        }
        if !offset.is_multiple_of(align as usize) {
            fail!(
                self,
                pc,
                "access [{offset}, {end}) is not {align}-byte aligned"
            );
        }
    }

    // [operand-compared-type-has-layout, operand-compared-type-not-reference]
    fn check_value_type(&mut self, pc: usize, ty: InternedType) {
        if self.provider.layout_by_ty(ty).is_none() {
            self.err(pc, "value comparison type has no published layout");
        }
        if matches!(view_type(ty), Type::ImmutRef { .. } | Type::MutRef { .. }) {
            self.err(pc, "value comparison on a reference type");
        }
    }

    /// Complexity: O(N * log(N)) in the number of destinations: they are
    /// sorted to find overlaps.
    // [op-dests-disjoint]
    fn check_disjoint_destinations(&mut self, pc: usize, dsts: &mut [Range<u64>]) {
        dsts.sort_unstable_by_key(|range| range.start);
        if let Some(w) = dsts.windows(2).find(|w| w[0].end > w[1].start) {
            fail!(
                self,
                pc,
                "destinations [{}, {}) and [{}, {}) overlap",
                w[0].start,
                w[0].end,
                w[1].start,
                w[1].end
            );
        }
    }

    // -----------------------------------------------------------------------
    // Calls
    // -----------------------------------------------------------------------

    /// Complexity: O(N * log(N)) in the ABI's pointer offsets and argument
    /// slots: each offset binary-searches the sorted argument slots.
    // [native-frame-fits, native-ptr-slots-in-args, native-descriptors-exist]
    fn check_native_abi(&mut self, pc: usize, abi: &NativeABI) {
        let base = self.func.frame_size();
        let total = abi.total_frame_size();
        // [native-frame-fits]
        match base.checked_add(total as usize) {
            None => self.err(pc, "native slot region overflows usize"),
            Some(end) if end > self.func.extended_frame_size => fail!(
                self,
                pc,
                "native slot region [{base}, {end}) exceeds extended_frame_size {}",
                self.func.extended_frame_size
            ),
            Some(_) => {},
        }
        // [native-ptr-slots-in-args]
        for &off in abi.heap_ptr_offsets() {
            let off_end = off.0 as u64 + PTR_SLOT.0 as u64;
            if off_end > total as u64 {
                fail!(
                    self,
                    pc,
                    "native heap pointer offset {} exceeds the slot region ({total})",
                    off.0
                );
            }
            if !off.0.is_multiple_of(PTR_SLOT.1) {
                fail!(
                    self,
                    pc,
                    "native heap pointer offset {} is not {}-byte aligned",
                    off.0,
                    PTR_SLOT.1
                );
            }
            // `args` is sorted by offset and non-overlapping (`NativeABI::new`),
            // so the only candidate is the last slot starting at or before
            // `off`.
            let inside_arg = range_inside_slot(off.0, PTR_SLOT.0, abi.args(), |slot| {
                (slot.offset, slot.size)
            });
            if !inside_arg {
                fail!(
                    self,
                    pc,
                    "native heap pointer offset {} is not inside an argument slot",
                    off.0
                );
            }
        }
        // [native-descriptors-exist]
        for (i, id) in abi.required_descriptors().iter().enumerate() {
            if self.provider.descriptor(*id).is_none() {
                fail!(self, pc, "native required descriptor {i} ({id}) is unknown");
            }
        }
    }

    // [call-callee-fits]
    fn check_direct_callee(&mut self, pc: usize, callee: &Function) {
        let region = self
            .func
            .extended_frame_size
            .saturating_sub(self.func.frame_size());
        if callee.param_region_size > region {
            fail!(
                self,
                pc,
                "CallByPtr: callee param_region_size {} exceeds the callee region ({region})",
                callee.param_region_size
            );
        }
        // Callees are checked before publication, so return slots are sorted
        // and disjoint. Their final end bounds the whole list in O(1).
        if let Some((i, slot)) = callee.return_slots.iter().enumerate().next_back() {
            let end = slot.end();
            if end > region {
                fail!(self, pc, "CallByPtr: callee return slot {i} [{}, {end}) exceeds the callee region ({region})", slot.offset.0);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Descriptors and small checks
    // -----------------------------------------------------------------------

    /// Resolves `descriptor_id`, reporting an unknown id on behalf of `op`.
    /// The result borrows the provider, not the checker, so callers can keep
    /// reporting while holding it.
    fn descriptor_or_report(
        &mut self,
        pc: usize,
        op: &str,
        descriptor_id: DescriptorId,
    ) -> Option<&'a ObjectDescriptorInner> {
        let provider: &'a P = self.provider;
        let inner = provider.descriptor(descriptor_id).map(|d| d.inner());
        if inner.is_none() {
            fail!(self, pc, "{op}: unknown descriptor_id {descriptor_id}");
        }
        inner
    }

    // [desc-vec-stride-matches]
    fn check_vector_descriptor(
        &mut self,
        pc: usize,
        op: &str,
        descriptor_id: DescriptorId,
        elem_size: u32,
    ) {
        match self.descriptor_or_report(pc, op, descriptor_id) {
            None | Some(ObjectDescriptorInner::Trivial) => {},
            Some(ObjectDescriptorInner::Vector {
                elem_size: descriptor_elem_size,
                elem_pointer_offsets,
            }) if !elem_pointer_offsets.is_empty() => {
                if *descriptor_elem_size != elem_size {
                    fail!(self, pc, "{op}: elem_size {elem_size} does not match Vector descriptor_id {descriptor_id} elem_size {descriptor_elem_size}");
                }
            },
            Some(_) => fail!(
                self,
                pc,
                "{op}: descriptor_id {descriptor_id} is not a non-empty Vector or Trivial"
            ),
        }
    }

    // TODO(metering): validate branch gas fields are populated.
    // [op-jump-in-code]
    fn check_jump(&mut self, pc: usize, target: CodeOffset) {
        let code_len = self.func.code.ops().len();
        if (target.0 as usize) >= code_len {
            fail!(
                self,
                pc,
                "jump target {} out of bounds (code length {code_len})",
                target.0
            );
        }
    }

    // [op-copy-width-nonzero]
    fn check_nonzero_size(&mut self, pc: usize, size: u32) {
        if size == 0 {
            self.err(pc, "size must be > 0");
        }
    }

    // [op-heap-window-no-wrap]
    fn check_offset_size(&mut self, pc: usize, offset: u32, size: u32) {
        if offset.checked_add(size).is_none() {
            fail!(self, pc, "offset {offset} + size {size} overflows u32");
        }
    }

    // [op-enum-field-skips-tag]
    fn check_enum_field_offset(&mut self, pc: usize, offset: u32) {
        if offset < ENUM_DATA_OFFSET as u32 {
            fail!(
                self,
                pc,
                "enum field offset {offset} is below ENUM_DATA_OFFSET ({ENUM_DATA_OFFSET})"
            );
        }
    }
}

/// One step of `pack`: places a positive-sized value at the next offset
/// aligned for it and returns `(offset, end)`. Used for parameter, return and
/// captured slots. All arithmetic is checked in the `u32` representation the
/// micro-ops use.
fn checked_packed_slot(cursor: u32, size: u32, align: u32) -> Option<(u32, u32)> {
    if size == 0 || !is_valid_align(align as usize) {
        return None;
    }
    let offset = cursor.checked_add(align - 1)? & !(align - 1);
    Some((offset, offset.checked_add(size)?))
}

/// Whether a range fits within one slot of a sorted, disjoint slot list.
/// Native ABIs guarantee that ordering at construction; malformed function
/// parameter lists are independently rejected by the parameter slot checks.
fn range_inside_slot<T>(
    start: u32,
    width: u32,
    slots: &[T],
    bounds: impl Fn(&T) -> (u32, u32),
) -> bool {
    let i = slots.partition_point(|slot| bounds(slot).0 <= start);
    slots[..i].last().is_some_and(|slot| {
        let (offset, size) = bounds(slot);
        start as u64 + width as u64 <= offset as u64 + size as u64
    })
}
