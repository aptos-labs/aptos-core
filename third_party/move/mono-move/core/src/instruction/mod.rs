// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! # Runtime Instruction Set (Micro-ops)
//!
//! Defines the low-level instruction set that the MonoMove interpreter
//! executes. These micro-ops are emitted by the runtime compiler
//! (monomorphizer). They operate on a flat frame-pointer-
//! relative memory model — no operand stack, no type metadata at runtime.
//!
//! ## Design overview
//!
//! - **Highly specialized**: we are not aiming for a minimal set of micro-ops.
//!   Specialized variants (e.g. `HeapMoveFrom8` for the common 8-byte case)
//!   are preferred when they enable faster dispatch or more efficient interpreter code.
//!
//! - **Fixed-size micro-ops**: each [`MicroOp`] variant should fit in a fixed
//!   number of bytes so side-tables (e.g. source maps, gas tables) can be
//!   indexed by program counter without indirection.
//!
//! - **Variable-size frame slots**: frame slots are variable-sized. Each
//!   micro-op makes the width explicit — either baked into the opcode name
//!   (e.g. `Move8` = 8 bytes) or as an explicit `size` field.
//!
//! - **Inline (flat) structs**: most structs are stored inline in the frame,
//!   not heap-allocated. The existing data movement ops (`Move`, `Move8`)
//!   already handle inline structs. The `Heap*` ops are only for structs
//!   that must live on the heap (e.g. too large to inline or enums).
//!
//! - **Calling convention**: the VM uses a single flat linear buffer as its
//!   call stack. Each frame contains slots followed by a
//!   [`FRAME_METADATA_SIZE`]-byte metadata section `(saved_pc, saved_fp,
//!   saved_func_ptr)`.
//!
//!   ```text
//!                 caller frame                           callee frame
//!     ┌──────────────────────────────────┐   ┌──────────────────────────────┐
//!     │                        │ saved  ││   │                              │
//!     │  caller slots          │  pc    ││   │  params     │  other slots   │
//!     │                        │  fp    ││   │                              │
//!     │                        │func_ptr││   │                              │
//!     └──────────────────────────────────┘   └──────────────────────────────┘
//!                              ▲             ▲
//!                         metadata (24B)     fp
//!   ```
//!
//!   **Call**: the compiler emits explicit micro-ops to place arguments
//!   into the callee's parameter region. Various call instructions
//!   write the metadata `(pc, fp, func_ptr)` at the end of the caller frame,
//!   then set `fp` to the callee frame.
//!   **Return**: the compiler emits explicit micro-ops to write return
//!   values at the start of the callee's frame (potentially overwriting
//!   parameter slots). The `Return` instruction itself implicitly restores
//!   `pc`/`fp` from the metadata at `fp - FRAME_METADATA_SIZE`.
//!
//! ## Design decisions to revisit
//!
//! - **Addressing modes**: most operands are fp-relative offsets today.
//!   Secondary modes: immediate (`*Imm`), pointer + static-offset
//!   (`HeapMoveFrom`), pointer + dynamic-offset (`VecLoadElem`).
//!     - Right now, offsets are `u32` wrapped in [`FrameOffset`]. Do we want
//!       something more packed?
//!     - Do we need other addressing modes?
//!     - Which instructions should support which addressing modes?
//!
//! - **Size specialization**: 8-byte variants (`Move8`, `HeapMoveFrom8`,
//!   `HeapMoveTo8`) fast-path the common primitive/pointer size. May want
//!   `Move16` (fat pointers) and others.
//!
//! - **Branch design**: fused compare-and-branch (current) vs separate
//!   `Cmp` + `BranchTrue`/`BranchFalse`. Fused is standard for bytecode VMs.
//!
//! - **Immediate representation**: instructions like `StoreImm8` carry a
//!   `u64`, but the same instruction is used for other 8-byte types (addresses,
//!   bools, pointers). Should immediates be `u64` or `[u8; 8]`? `u64` is
//!   convenient but conflates the bit pattern with an integer type.
//!
//! - **Endianness**: the VM currently assumes native byte order. If
//!   instructions or memory layouts need to be portable across architectures,
//!   we'll be in trouble.
//!
//! - **Encoding**: Rust enum is convenient for prototyping but may not be
//!   optimal. Revisit for production.
//!
//! ## Naming conventions
//!
//! Micro-op names follow the pattern `{Op}{Modifier}{Type}{Size}`:
//!
//! - **Op**: the operation (`Store`, `Move`, `Add`, `HeapMoveFrom`, `Vec`, …)
//! - **Modifier**: addressing or source mode (`Imm` = immediate)
//! - **Type**: data type when relevant (`U64`, …)
//! - **Size**: byte width when specialized (`8` = 8 bytes)
//!
//! Examples: `StoreImm8`, `AddU64Imm`, `HeapMoveFrom8`, `VecLoadElem`.
//!
//! Operand ordering: destination (`dst`) or branch target (`target`) comes
//! first, followed by sources and immediates.
//!
//! ## Heap object descriptor table
//!
//! Frame slots that refer to heap objects store a raw pointer to the heap
//! allocation. Every heap object has a header
//! `[descriptor_id: u32 | size_in_bytes: u32]`.
//! `descriptor_id` selects the object's tracing descriptor. A `PointerMap` locates
//! pointers by byte offset or by the layout of a nested inline struct.
//!
//! - **Trivial** — no internal heap pointers; GC just copies the blob.
//! - **Closure** has one pointer to the captured-data object.
//! - **Struct** has one map relative to the start of the payload.
//! - **Enum** uses the tag to select a map relative to the data after the tag.
//! - **Vector** repeats its element map at each `elem_size` stride.
//! - **CapturedData** has one map relative to the start of the captured values.

use crate::{
    align::{align_up, MAX_ALIGN},
    interner::{view_function_ref, InternedFunctionRef, InternedIdentifier, InternedModuleId},
    native::{FrameSlot, NativeABI, NativeIdx},
    pointer_map::PointerMap,
    types::{
        display_type, display_type_list, view_name, InternedType, InternedTypeList, VariantTag,
    },
    value_layout::LayoutId,
    FunctionPtr,
};
use move_binary_format::file_format::ConstantPoolIndex;
use move_core_types::{function::ClosureMask, int256::U256};
use std::fmt;

// Submodules for instruction.
mod operands;
mod unspecialized;
pub use operands::{FrameOperandAccess, OperandKind, OperandLayoutError};
pub use unspecialized::{
    CmpKind, IntBinaryOp, IntCastOp, IntCmpOp, IntNegateOp, IntOperand, IntShiftOp, IntTy,
    IntWidth, JumpIntCmpOp, JumpValueCmpOp, JumpValueRefCmpOp, ShiftOperand, ValueCmpOp,
    ValueRefCmpOp,
};

/// A typed wrapper around a `u32` frame-pointer-relative byte offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameOffset(pub u32);

impl From<FrameOffset> for usize {
    #[inline(always)]
    fn from(o: FrameOffset) -> usize {
        o.0 as usize
    }
}

impl std::ops::Add<u32> for FrameOffset {
    type Output = usize;

    #[inline(always)]
    fn add(self, rhs: u32) -> usize {
        self.0 as usize + rhs as usize
    }
}

/// A typed wrapper around a `u32` program-counter offset (instruction index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodeOffset(pub u32);

impl From<CodeOffset> for usize {
    #[inline(always)]
    fn from(o: CodeOffset) -> usize {
        o.0 as usize
    }
}

/// Typed index into the program's object descriptor table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DescriptorId(pub u32);

impl DescriptorId {
    #[inline(always)]
    pub fn as_usize(self) -> usize {
        self.0 as usize
    }

    #[inline(always)]
    pub fn as_u32(self) -> u32 {
        self.0
    }
}

impl std::fmt::Display for DescriptorId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Sized frame slot: a region of the frame with a byte offset (relative to
/// frame pointer), size (in bytes), and alignment (in bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizedSlot {
    pub offset: FrameOffset,
    pub size: u32,
    pub align: u32,
}

impl SizedSlot {
    /// One past the slot's last byte. Two `u32`s widened to `usize` cannot
    /// overflow on a 64-bit target.
    pub fn end(&self) -> usize {
        self.offset.0 as usize + self.size as usize
    }
}

/// Reference to the target function of a closure.
///
/// Its in-memory representation inside a closure heap object (tag, padding,
/// payload) is given by [`CLOSURE_FUNC_REF_SIZE`] and associated constants.
#[derive(Clone)]
pub enum ClosureFuncRef {
    /// Local function, already monomorphized and materialized.
    Resolved(FunctionPtr),
    /// Function named symbolically by its `(module, name, type args)` identity,
    /// resolved to a pointer lazily at call time.
    Unresolved(InternedFunctionRef),
}

impl fmt::Display for ClosureFuncRef {
    // SAFETY: the `Resolved` arm's `as_ref_unchecked` and `Unresolved` arm's
    // `view_*` helpers are sound only because display happens while the guard
    // keeps the arena and function pointers alive. TODO(completeness): have a safe display
    // impl that takes the guard.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClosureFuncRef::Resolved(ptr) => {
                let func = unsafe { ptr.as_ref_unchecked() };
                write!(f, "Resolved({})", func.name())
            },
            ClosureFuncRef::Unresolved(func_ref) => {
                write!(
                    f,
                    "Unresolved({})",
                    view_name(view_function_ref(*func_ref).func_name)
                )
            },
        }
    }
}

/// Operand data for [`MicroOp::PackClosure`].
///
/// Boxed so the micro-op enum stays small despite the variable-length
/// `captured` list.
#[derive(Clone)]
pub struct PackClosureOp {
    /// Frame slot that receives the heap pointer to the closure object.
    pub dst: FrameOffset,
    /// Target function.
    pub func_ref: ClosureFuncRef,
    /// Bit `i` is set when parameter `i` (zero-based) is captured. The caller
    /// supplies all other arguments, including those at indices 64 and above.
    pub mask: ClosureMask,
    /// Whether the target is persistent (public or `#[persistent]`). Only a
    /// closure over a persistent target can be serialized.
    pub persistent: bool,
    /// GC trace descriptor for the allocated `ClosureCapturedData`
    /// (Materialized) object. `Some` iff this closure captures at least one
    /// value; otherwise `None` and no captured-data object is allocated. A
    /// pointer-free capture uses the reserved `TRIVIAL_DESCRIPTOR_ID` (trace
    /// nothing); a pointer-bearing capture uses a `CapturedData` descriptor
    /// listing the heap-pointer offsets.
    ///
    /// The closure object's own descriptor is implicit: it is always the
    /// reserved `CLOSURE_DESCRIPTOR_ID` slot in the descriptor table.
    pub captured_data_descriptor_id: Option<DescriptorId>,
    /// Byte width of the captured values region: the natural-aligned layout of
    /// `captured`. `0` for a non-capturing closure.
    pub values_size: u32,
    /// Layout of the captured values: an anonymous struct with one field per
    /// capture, in capture order. Serialization takes each capture's layout
    /// from here instead of from the target's parameter types, so it never has
    /// to load the target. [`None`] for a non-capturing closure.
    pub captured_layout_id: Option<LayoutId>,
    /// Sources (in caller's frame) of the captured values, in the order that
    /// `mask.is_captured(i)` is true — i.e. ascending `i` through the
    /// function's parameter list.
    pub captured: Vec<SizedSlot>,
}

/// Operand data for [`MicroOp::CallClosure`].
#[derive(Clone, Debug)]
pub struct CallClosureOp {
    /// Frame slot holding the closure heap pointer.
    pub closure_src: FrameOffset,
    /// The closure's function type at this call site, with type arguments
    /// substituted. A closure decoded from bytes can name any function, so its
    /// target is checked against this type when it is resolved.
    pub closure_ty: InternedType,
    /// Non-captured argument sources, all within the caller's data region.
    /// Ordered by ascending parameter index `i` where `mask.is_captured(i)`
    /// is false.
    pub provided_args: Vec<SizedSlot>,
}

/// Operand data for [`MicroOp::VecPack`].
#[derive(Clone, Debug)]
pub struct VecPackOp {
    /// Frame slot that receives the vector's heap pointer.
    pub dst: FrameOffset,
    /// GC trace descriptor for the allocated vector object.
    pub descriptor_id: DescriptorId,
    /// Byte width of one element.
    pub elem_size: u32,
    /// Element sources (in the current frame), in element order.
    pub srcs: Vec<FrameOffset>,
}

/// Operand data for [`MicroOp::VecUnpack`].
#[derive(Clone, Debug)]
pub struct VecUnpackOp {
    /// Frame slot holding the vector's heap pointer (by value, not a
    /// reference).
    pub src: FrameOffset,
    /// Byte width of one element.
    pub elem_size: u32,
    /// Element destinations (in the current frame), in element order.
    pub dsts: Vec<FrameOffset>,
}

#[derive(Clone)]
pub enum MicroOp {
    //======================================================================
    // Data movement
    //======================================================================
    // Move data between frame slots or store constants.
    // `Move8` fast-paths 8-byte values; `Move` handles arbitrary sizes.
    //
    // May want:
    // - `Move16` (fat pointers) + other sizes,
    // - `StoreImm` to handle arbitrary sizes,
    // - bulk data movement.
    //======================================================================
    /// Store an immediate byte (1 byte) at the `dst` frame slot.
    /// Can be used for various 1-byte values (`bool`, `u8`, `i8`).
    StoreImm1 {
        dst: FrameOffset,
        imm: u8,
    },

    /// Store 2 immediate bytes into the destination slot. Same LE convention
    /// as `StoreImm8`: `u16.to_le_bytes()` / `i16.to_le_bytes()`.
    StoreImm2 {
        dst: FrameOffset,
        imm: [u8; 2],
    },

    /// Store 4 immediate bytes into the destination slot. Same LE convention
    /// as `StoreImm8`: `u32.to_le_bytes()` / `i32.to_le_bytes()`.
    StoreImm4 {
        dst: FrameOffset,
        imm: [u8; 4],
    },

    /// Store 8 immediate bytes into the destination slot. `imm` is the
    /// little-endian (LE) byte representation of the value:
    /// `u64.to_le_bytes()` for unsigned and `i64.to_le_bytes()` (i.e.
    /// two's-complement) for signed. The 2/4-byte primitives (`u16`/`u32`/
    /// `i16`/`i32`) are widened to 8 bytes by the lowerer.
    StoreImm8 {
        dst: FrameOffset,
        imm: [u8; 8],
    },

    /// Store 16 immediate bytes into the destination slot. Same LE
    /// convention as `StoreImm8`: `u128.to_le_bytes()` / `i128.to_le_bytes()`.
    ///
    /// TODO(perf): use a side table instead of boxing.
    StoreImm16 {
        dst: FrameOffset,
        imm: Box<[u8; 16]>,
    },

    /// Store 32 immediate bytes into the destination slot. For numeric
    /// values, same LE convention as `StoreImm8`: `U256.to_le_bytes()` /
    /// `I256.to_le_bytes()`. `AccountAddress` is not numeric — it's a
    /// 32-byte identifier — so its bytes are copied as-is, with no LE
    /// reinterpretation.
    ///
    /// TODO(perf): use a side table instead of boxing.
    StoreImm32 {
        dst: FrameOffset,
        imm: Box<[u8; 32]>,
    },

    /// Copy 8 bytes from `src` to `dst`. Neither slot need be 8-aligned: a
    /// size-8 aggregate (e.g. `{u32, u32}`, align 4) can sit at a 4-aligned
    /// field offset.
    Move8 {
        dst: FrameOffset,
        src: FrameOffset,
    },

    /// Copy `size` bytes from `src` to `dst`.
    Move {
        dst: FrameOffset,
        src: FrameOffset,
        size: u32,
    },

    //======================================================================
    // Arithmetic & bitwise (specialized u64)
    //======================================================================
    // Fast-path variants for u64 slot-slot and immediate-form ops. All
    // arithmetic is checked.
    //======================================================================

    // --- Add ---
    /// `dst = lhs + rhs` (u64, checked).
    AddU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = src + imm` (u64, checked).
    AddU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u64,
    },

    // --- Sub ---
    /// `dst = lhs - rhs` (u64, checked).
    SubU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = src - imm` (u64, checked).
    SubU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u64,
    },

    /// `dst = imm - src` (u64, checked). Reverse immediate subtract.
    RSubU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u64,
    },

    // --- Mul ---
    /// `dst = lhs * rhs` (u64, checked).
    MulU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = src * imm` (u64, checked).
    MulU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u64,
    },

    // --- Div ---
    /// `dst = lhs / rhs` (u64). Aborts on division by zero.
    DivU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = src / imm` (u64). Unchecked; lowering guarantees `imm != 0`.
    DivU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u64,
    },

    // --- Mod ---
    /// `dst = lhs % rhs` (u64). Aborts on division by zero.
    ModU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = src % imm` (u64). Unchecked; lowering guarantees `imm != 0`.
    ModU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u64,
    },

    // --- Bitwise ---
    /// `dst = lhs & rhs` (u64, bitwise AND).
    BitAndU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = lhs | rhs` (u64, bitwise OR).
    BitOrU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = lhs ^ rhs` (u64, bitwise XOR).
    BitXorU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    // --- Shifts ---
    //
    // The shift amount is a u8 (matching Move bytecode, where the rhs of
    // `Shl`/`Shr` is always u8). For the reg-reg forms, `rhs` is the offset
    // of a 1-byte slot; the interpreter reads exactly one byte from it.
    /// `dst = lhs << rhs` (u64). `rhs` is a 1-byte slot. Aborts if `rhs >= 64`.
    ShlU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = src << imm` (u64). Unchecked; lowering guarantees `imm < 64`.
    ShlU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u8,
    },

    /// `dst = lhs >> rhs` (u64, logical right shift). `rhs` is a 1-byte slot.
    /// Aborts if `rhs >= 64`.
    ShrU64 {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = src >> imm` (u64, logical right shift).
    /// Unchecked; lowering guarantees `imm < 64`.
    ShrU64Imm {
        dst: FrameOffset,
        src: FrameOffset,
        imm: u8,
    },

    //======================================================================
    // Arithmetic & bitwise (unspecialized, per-kind variants)
    //======================================================================
    // Per-kind variants that tag-dispatch on the operand type at runtime.
    // See [`IntBinaryOp`] / [`IntShiftOp`] / [`IntNegateOp`] for operand
    // layout and semantics; the set of which `(op, type)` combinations are
    // unspecialized vs. promoted to dedicated variants follows the
    // specialization principle described in [`unspecialized`].
    //
    // TODO(perf): heap-boxing wide imm operands inside [`IntOperand`] costs an
    // allocation and a pointer-chase per micro-op. A side-table keyed by
    // `pc` would improve cache locality and let the inline op stay
    // pointer-free; revisit once we have profiling data to motivate it.
    //======================================================================
    IntAdd(IntBinaryOp),
    IntSub(IntBinaryOp),
    IntMul(IntBinaryOp),
    IntDiv(IntBinaryOp),
    IntMod(IntBinaryOp),
    IntBitAnd(IntBinaryOp),
    IntBitOr(IntBinaryOp),
    IntBitXor(IntBinaryOp),
    IntShl(IntShiftOp),
    IntShr(IntShiftOp),
    IntNegate(IntNegateOp),
    IntCast(IntCastOp),

    //======================================================================
    // Comparison & boolean logic (1-byte boolean results)
    //======================================================================
    // Invariant: every boolean slot read or written here holds exactly
    // `0` (false) or `1` (true). Out-of-range values (2, 3, ...) are not
    // valid booleans and are never produced by these ops.
    //======================================================================
    /// `dst = (lhs <op> rhs)`, writing a 1-byte boolean. See [`IntCmpOp`].
    IntCmp(IntCmpOp),

    /// `dst = (lhs == rhs)` (or `!=`), a structural equality over aggregate
    /// values (vectors, structs). `lhs`/`rhs` are the operand slots; a vector
    /// slot holds a pointer to its heap data, which the comparison reads
    /// through. See [`ValueCmpOp`].
    ValueCmp(ValueCmpOp),

    /// `dst = (lhs == rhs)` (or `!=`), a structural equality where `lhs`/`rhs`
    /// hold references (16-byte fat pointers) read through to the operand
    /// values. See [`ValueRefCmpOp`].
    ValueRefCmp(ValueRefCmpOp),

    /// `dst = !src`, both `dst` and `src` are 1-byte booleans.
    BoolNot {
        dst: FrameOffset,
        src: FrameOffset,
    },

    /// `dst = lhs AND rhs`; `dst`, `lhs`, `rhs` are 1-byte booleans.
    BoolAnd {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    /// `dst = lhs OR rhs`; `dst`, `lhs`, `rhs` are 1-byte booleans.
    BoolOr {
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
    },

    //======================================================================
    // Calls and return
    //======================================================================
    // Arguments should already be in the callee's parameter region; each call
    // writes the frame metadata and moves `fp` (module docs, "Calling
    // convention").
    //
    // Move-function calls vary on two axes:
    //
    //   | callee named by | checked    | exempt           |
    //   |-----------------|------------|------------------|
    //   | module + name   | CallByName | CallByNameExempt |
    //   | pointer         | CallByPtr  | CallByPtrExempt  |
    //
    // A by-name site may be patched only to the pointer op in its column,
    // pointing at the function the name resolves to. Checking an exempt call
    // is harmless; exempting a checked call is unsound. `CallClosure` (with
    // the closure ops) is always checked.
    //======================================================================
    /// Calls the function named by `module_id`, `func_name`, and `ty_args`.
    /// Checked: records the call with the reentrancy checker and tags the
    /// callee's saved return PC so its `Return` undoes that record.
    CallByName {
        module_id: InternedModuleId,
        func_name: InternedIdentifier,
        ty_args: InternedTypeList,
    },

    /// Calls the function named by `module_id`, `func_name`, and `ty_args`.
    /// Exempt: emitted only for a callee in the caller's module without
    /// `#[module_lock]`.
    CallByNameExempt {
        module_id: InternedModuleId,
        func_name: InternedIdentifier,
        ty_args: InternedTypeList,
    },

    /// Calls the function at `ptr`. Checked, like [`MicroOp::CallByName`];
    /// only a `CallByName` site may be patched to it.
    // TODO(perf): Dead code until a pass patches resolved call sites.
    CallByPtr {
        ptr: FunctionPtr,
    },

    /// Calls the function at `ptr`. Exempt, like
    /// [`MicroOp::CallByNameExempt`]; only a `CallByNameExempt` site may be
    /// patched to it.
    // TODO(perf): Dead code until a pass patches resolved call sites.
    CallByPtrExempt {
        ptr: FunctionPtr,
    },

    /// Call a native function. Native functions follow the same calling convention,
    /// meaning that the specializer has already emitted micro-ops to place arguments
    /// into the callee's argument region.
    //
    // TODO(perf): [`NativeABI`] is boxed to avoid increasing the micro-op size. Should revisit
    // and see if we want to move it into a side table instead.
    //
    // TODO(correctness): revisit `is_allocating()` for this op when heap allocation
    // within natives is sorted out.
    CallNative {
        native_idx: NativeIdx,
        ty_args: InternedTypeList,
        abi: Box<NativeABI>,
    },

    /// Return from the current function call. The specializer has already
    /// emitted micro-ops to write return values at the start of the
    /// callee's frame. This instruction implicitly restores `pc` and `fp`
    /// from the metadata at `fp - FRAME_METADATA_SIZE`. If the saved `pc`
    /// carries the reentrancy tag, it first undoes the checked call's
    /// reentrancy record.
    Return,

    //======================================================================
    // Control flow
    //======================================================================
    // Fused compare-and-branch (no separate cmp + flags).
    //
    // Boolean branches: booleans could be represented as small integers
    // (0 = false, non-zero = true) and handled with a dedicated
    // `JumpIfTrue` / `JumpIfNotZeroU8` variant. Open questions: how to
    // handle "dirty" bools (values other than 0 or 1).
    //
    // May want:
    // - more conditions: ==, !=, >, <=, and const variants,
    // - something for enum dispatch (jump table)?
    //======================================================================
    /// Unconditional jump.
    ///
    /// `gas` is the cost of the destination block, charged before
    /// the jump transfers control.
    Jump {
        target: CodeOffset,
        gas: u64,
    },

    /// Jump to `target` if the u64 at `src` is **not** zero.
    ///
    /// `gas_taken` / `gas_fallthrough` are the costs of the taken and
    /// fallthrough destination blocks. The interpreter charges exactly one,
    /// for the block it transfers into, before updating the pc. (Shared by
    /// all conditional jumps below.)
    ///
    /// TODO(perf): if instruction size becomes a concern, move these gas costs out
    /// of the jump variants into a per-pc side table.
    JumpNotZeroU64 {
        target: CodeOffset,
        src: FrameOffset,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if the byte at `src` is **not** zero.
    JumpNotZeroByte {
        target: CodeOffset,
        src: FrameOffset,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if the byte at `src` **is** zero.
    JumpZeroByte {
        target: CodeOffset,
        src: FrameOffset,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Unspecialized fused compare-and-branch: jump to `target` if
    /// `op(lhs, rhs)` holds, dispatching on the operand type.
    JumpIntCmp(JumpIntCmpOp),

    /// Fused structural-equality compare-and-branch: jump to `target` if
    /// `lhs == rhs` (or `!=`) over inline values. See [`JumpValueCmpOp`].
    JumpValueCmp(JumpValueCmpOp),

    /// Fused structural-equality compare-and-branch where `lhs`/`rhs` hold
    /// references (16-byte fat pointers) read through to the operand values.
    /// See [`JumpValueRefCmpOp`].
    JumpValueRefCmp(JumpValueRefCmpOp),

    /// Jump to `target` if the u64 at `src` is **>=** `imm`.
    JumpGreaterEqualU64Imm {
        target: CodeOffset,
        src: FrameOffset,
        imm: u64,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if the u64 at `src` is **<** `imm`.
    JumpLessU64Imm {
        target: CodeOffset,
        src: FrameOffset,
        imm: u64,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if the u64 at `src` is **>** `imm`.
    JumpGreaterU64Imm {
        target: CodeOffset,
        src: FrameOffset,
        imm: u64,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if the u64 at `src` is **<=** `imm`.
    JumpLessEqualU64Imm {
        target: CodeOffset,
        src: FrameOffset,
        imm: u64,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if u64 at `lhs` < u64 at `rhs`.
    JumpLessU64 {
        target: CodeOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if u64 at `lhs` >= u64 at `rhs`.
    JumpGreaterEqualU64 {
        target: CodeOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Jump to `target` if u64 at `lhs` != u64 at `rhs`.
    JumpNotEqualU64 {
        target: CodeOffset,
        lhs: FrameOffset,
        rhs: FrameOffset,
        gas_taken: u64,
        gas_fallthrough: u64,
    },

    /// Abort the current execution with a u64 abort code, read from
    /// `code`.
    Abort {
        code: FrameOffset,
    },

    /// Abort the current execution with a u64 abort code and a
    /// `vector<u8>` message read from `message`. The interpreter
    /// copies the bytes out, validates them as UTF-8, and enforces
    /// the abort-message size limit.
    AbortMsg {
        code: FrameOffset,
        message: FrameOffset,
    },

    //======================================================================
    // Vector operations
    //======================================================================
    // Heap-allocated: [header | length | elements...].
    // Capacity is derived from the header's size field.
    // A null pointer represents an empty vector (no allocation).
    // `elem_size` is baked into each instruction (statically known).
    //
    // May want:
    // - VecMoveRange (bulk move between vectors) — tricky: this is
    //   really a memcpy between two heap-allocated regions, but we
    //   currently have no vector-to-vector addressing mode,
    // - specializations for common element sizes (e.g. 1-byte for
    //   byte strings, 8-byte for primitives).
    //======================================================================
    /// Initialize an empty vector by writing a null pointer to `dst`.
    /// No heap allocation occurs; the first `VecPushBack` allocates lazily
    /// using the `descriptor_id` and `elem_size` it carries.
    VecNew {
        dst: FrameOffset,
    },

    /// Write the length (u64) of the vector to `dst`.
    /// `vec_ref` is a 16-byte fat pointer `(base, offset)` whose target
    /// holds the vector's heap pointer.
    VecLen {
        dst: FrameOffset,
        vec_ref: FrameOffset,
    },

    /// Append an element. Copies `elem_size` bytes from `elem`
    /// into the vector. If the vector is null (empty), allocates a new
    /// buffer using `descriptor_id`. If capacity is exceeded, reallocates
    /// (bump) and writes the new pointer back through `vec_ref`.
    /// `vec_ref` is a 16-byte fat pointer whose target holds the vector's
    /// heap pointer. MAY TRIGGER GC.
    VecPushBack {
        vec_ref: FrameOffset,
        elem: FrameOffset,
        elem_size: u32,
        descriptor_id: DescriptorId,
    },

    /// Pop last element. Copies `elem_size` bytes to `dst`.
    /// `vec_ref` is a 16-byte fat pointer whose target holds the vector's
    /// heap pointer. Aborts if empty.
    VecPopBack {
        dst: FrameOffset,
        vec_ref: FrameOffset,
        elem_size: u32,
    },

    /// Read vector[idx]. Copies `elem_size` bytes to `dst`.
    /// `vec_ref` is a 16-byte fat pointer whose target holds the vector's
    /// heap pointer. Aborts if out of bounds.
    VecLoadElem {
        dst: FrameOffset,
        vec_ref: FrameOffset,
        idx: FrameOffset,
        elem_size: u32,
    },

    /// Write vector[idx]. Copies `elem_size` bytes from `src`.
    /// `vec_ref` is a 16-byte fat pointer whose target holds the vector's
    /// heap pointer. Aborts if out of bounds.
    VecStoreElem {
        vec_ref: FrameOffset,
        idx: FrameOffset,
        src: FrameOffset,
        elem_size: u32,
    },

    /// Create a vector of exactly [`VecPackOp::srcs`]`.len()` elements: one
    /// allocation at exact capacity (this part MAY TRIGGER GC), then one
    /// element copy per source slot, then the heap pointer is written to
    /// [`VecPackOp::dst`].
    ///
    /// Use `VecNew` fast path instead (null pointer, no allocation), when
    /// [`VecPackOp::srcs`] are empty.
    VecPack(Box<VecPackOp>),

    /// Destructure a vector into [`VecUnpackOp::dsts`]`.len()` element slots.
    /// [`VecUnpackOp::src`] holds the vector's heap pointer by value. Errors
    /// unless the vector's length equals [`VecUnpackOp::dsts`]`.len()` exactly
    /// (in either direction); a null pointer is the empty vector, so unpack
    /// with zero [`VecUnpackOp::dsts`] succeeds on it.
    VecUnpack(Box<VecUnpackOp>),

    /// Swap vector[idx_a] and vector[idx_b]. `vec_ref` is a 16-byte fat pointer
    /// whose target holds the vector's heap pointer; `idx_a`/`idx_b` are u64
    /// slots. Errors if either index is out of bounds. Equal indices are valid.
    VecSwap {
        vec_ref: FrameOffset,
        idx_a: FrameOffset,
        idx_b: FrameOffset,
        elem_size: u32,
    },

    /// Creates a vector from the constant pool, allocating it on the heap and
    /// writing the data pointer into `dst`. The empty-vector constant creates
    /// a null pointer. MAY TRIGGER GC.
    StoreImmVec {
        dst: FrameOffset,
        idx: ConstantPoolIndex,
    },

    //======================================================================
    // Reference (fat pointer) operations
    //======================================================================
    // References are fat pointers: (base: *mut u8, offset: u64).
    // Fat pointers keep the base visible to GC; thin pointers would be
    // cheaper but GC couldn't identify the owning object.
    //
    // Even local references use fat pointers (with offset = 0), because
    // the same frame slot may hold either a local reference or a
    // reference into a heap object (e.g. a vector element), so we need a
    // uniform representation.
    //
    // May want:
    // - Specializations (e.g. ReadRef8/WriteRef8)
    //======================================================================
    /// Borrow a frame slot, producing a fat pointer `(base, offset)`.
    /// Writes 16 bytes at `[dst, dst+16)`:
    ///   - base   = fp + local (a stack address)
    ///   - offset = 0
    ///
    /// The resulting pointer slot is marked as containing a pointer. During
    /// GC, the collector checks whether a pointer falls within the heap
    /// address range — stack-local references like this one are ignored.
    SlotBorrow {
        dst: FrameOffset,
        local: FrameOffset,
    },

    /// Borrow a vector element, producing a fat pointer `(base, offset)`.
    /// `vec_ref` is a 16-byte fat pointer whose target holds the vector's
    /// heap pointer. Writes 16 bytes at `[dst, dst+16)`:
    ///   - base   = the vector's heap pointer
    ///   - offset = VEC_DATA_OFFSET + idx * elem_size
    ///
    /// Aborts if index is out of bounds.
    VecBorrow {
        dst: FrameOffset,
        vec_ref: FrameOffset,
        idx: FrameOffset,
        elem_size: u32,
    },

    /// Borrow a location within a heap object, producing a fat pointer.
    /// `obj_ref` is a 16-byte fat pointer `(base, ref_offset)` whose
    /// target holds the heap object pointer. Writes 16 bytes at
    /// `[dst, dst+16)`:
    ///   - base   = the object's heap pointer (read through `obj_ref`)
    ///   - offset = `offset` (byte offset from the object's start)
    ///
    /// Move semantics guarantee the offset is within bounds.
    HeapBorrow {
        dst: FrameOffset,
        obj_ref: FrameOffset,
        offset: u32,
    },

    /// Read through a fat pointer. Copies `size` bytes from the
    /// referenced location `(base + offset)` to `dst`.
    ReadRef {
        dst: FrameOffset,
        ref_ptr: FrameOffset,
        size: u32,
    },

    /// Write through a fat pointer. Copies `size` bytes from
    /// `src` to the referenced location `(base + offset)`.
    WriteRef {
        ref_ptr: FrameOffset,
        src: FrameOffset,
        size: u32,
    },

    /// Read within a heap object at a static offset: `obj_ref` is a fat pointer
    /// whose target holds the heap object pointer; copies `size` bytes at byte
    /// `offset` within the object into `dst`.
    HeapReadOffset {
        dst: FrameOffset,
        obj_ref: FrameOffset,
        offset: u32,
        size: u32,
    },

    /// Write within a heap object at a static offset: copies `size` bytes
    /// from `src` to byte `offset` within the object.
    HeapWriteOffset {
        obj_ref: FrameOffset,
        offset: u32,
        src: FrameOffset,
        size: u32,
    },

    /// Copies the 16-byte fat pointer from `src_ref` to `dst_ref`, while
    /// adding `offset` to the offset part of the fat pointer.
    ///
    /// Used to derive a field reference from a struct reference.
    DeriveRefOffsetImm {
        dst_ref: FrameOffset,
        src_ref: FrameOffset,
        offset: u32,
    },

    /// Read through a fat pointer (`ref_ptr`) with an extra immediate `offset`.
    /// Copies `size` bytes from the referenced location (after folding in the
    /// offset) to `dst`.
    ReadRefOffset {
        dst: FrameOffset,
        ref_ptr: FrameOffset,
        offset: u32,
        size: u32,
    },

    /// Write through a fat pointer (`ref_ptr`) with an extra immediate
    /// `offset`. Copies `size` bytes from `src` to the referenced location
    /// (after folding in the offset). Symmetric counterpart to `ReadRefOffset`.
    WriteRefOffset {
        ref_ptr: FrameOffset,
        offset: u32,
        src: FrameOffset,
        size: u32,
    },

    //======================================================================
    // Heap object operations (structs and enums)
    //======================================================================
    // These ops are for structs/enums that live on the heap. Most
    // structs are inline in the frame and use the data movement ops
    // instead; enums are always heap-allocated for now. The interpreter
    // treats heap structs and enums uniformly as ptr+offset load/store —
    // the compiler helpers (below) bake in the right offsets for each.
    //
    // `HeapMoveFrom8`/`HeapMoveTo8` specialize for 8-byte fields.
    //
    // May want:
    // - fused Pack/Unpack (allocate + initialize or destructure in one
    //   step; also addresses the bulk-move problem for call setup),
    // - More specializations for common sizes (HeapMoveFrom/To).
    //======================================================================
    /// Allocate a new heap object. Size is determined by the `Struct` or
    /// `Enum` descriptor at `descriptor_id`. Writes the heap pointer to
    /// `dst`. **MAY TRIGGER GC.**
    ///
    /// The allocated memory is zero-initialized. Revisit whether a fused
    /// Pack instruction (allocate + initialize in one step) would be
    /// preferable.
    HeapNew {
        dst: FrameOffset,
        descriptor_id: DescriptorId,
    },

    /// Copy 8 bytes from a heap object at `heap_ptr + offset` into `dst`.
    /// Neither `dst` nor `heap_ptr + offset` need be 8-aligned: a size-8
    /// aggregate (e.g. `{u32, u32}`, align 4) can sit at a 4-aligned slot
    /// or field offset.
    HeapMoveFrom8 {
        dst: FrameOffset,
        heap_ptr: FrameOffset,
        offset: u32,
    },

    /// Copy `size` bytes from a heap object at `heap_ptr + offset` into `dst`.
    HeapMoveFrom {
        dst: FrameOffset,
        heap_ptr: FrameOffset,
        offset: u32,
        size: u32,
    },

    /// Copy 8 bytes from `src` into a heap object at `heap_ptr + offset`.
    /// Neither `src` nor `heap_ptr + offset` need be 8-aligned: a size-8
    /// aggregate (e.g. `{u32, u32}`, align 4) can sit at a 4-aligned slot
    /// or field offset.
    HeapMoveTo8 {
        heap_ptr: FrameOffset,
        offset: u32,
        src: FrameOffset,
    },

    /// Write an immediate u64 into a heap object at `heap_ptr + offset`.
    /// `heap_ptr + offset` need not be 8-aligned (see `HeapMoveTo8`).
    HeapMoveToImm8 {
        heap_ptr: FrameOffset,
        offset: u32,
        imm: u64,
    },

    /// Copy `size` bytes from `src` into a heap object at `heap_ptr + offset`.
    HeapMoveTo {
        heap_ptr: FrameOffset,
        offset: u32,
        src: FrameOffset,
        size: u32,
    },

    //======================================================================
    // Global storage
    //======================================================================
    // Access to published resources. In every op `addr` holds the account
    // address and `ty` the resource type. Reads and writes are tracked in the
    // per-transaction read-write set.
    //======================================================================
    /// Write a 1-byte boolean into the destination slot `dst`: whether a
    /// resource of type `ty` exists at the address in `addr`.
    Exists {
        dst: FrameOffset,
        addr: FrameOffset,
        ty: InternedType,
    },

    /// Immutably borrow the resource of type `ty` at the address in `addr` and
    /// write a reference to it into the destination slot `dst`. The reference
    /// is a 16-byte fat pointer pointing directly at the value in global
    /// storage (no copy). Aborts if the resource does not exist.
    BorrowGlobal {
        dst: FrameOffset,
        addr: FrameOffset,
        ty: InternedType,
    },

    /// Mutably borrow the resource of type `ty` at the address in `addr` and
    /// write a reference to it into the destination slot `dst`. Unlike
    /// `BorrowGlobal`, the value is first copied into the current transaction's
    /// heap (copy-on-write) so it can be mutated in place; the 16-byte fat
    /// pointer points at that owned copy. Aborts if the resource does not
    /// exist.
    ///
    /// May trigger GC.
    BorrowGlobalMut {
        dst: FrameOffset,
        addr: FrameOffset,
        ty: InternedType,
    },

    /// Move the resource of type `ty` out of the address in `addr` and write
    /// the owned value into the destination slot `dst`. The owned value is an
    /// 8-byte heap pointer into the current transaction's heap (not a
    /// reference). The resource is marked deleted in global storage. Aborts if
    /// the resource does not exist.
    ///
    /// May trigger GC.
    MoveFrom {
        dst: FrameOffset,
        addr: FrameOffset,
        ty: InternedType,
    },

    /// Move the heap-allocated value pointer from the source slot `src` into global
    /// storage map as a resource of type `ty`, published under the address of the
    /// signer referenced by the `signer_ref`.
    MoveTo {
        signer_ref: FrameOffset,
        ty: InternedType,
        src: FrameOffset,
    },

    //======================================================================
    // Debugging
    //======================================================================
    /// Advance the interpreter's RNG and write a random u64 to `dst`.
    /// Provides easy access to randomness during execution, enabling
    /// stress tests based on random sequences of operations (e.g. GC
    /// correctness, heap layout robustness).
    StoreRandomU64 {
        dst: FrameOffset,
    },

    /// Unconditionally trigger a garbage collection cycle.
    /// Useful for testing GC correctness. Should not be emitted
    /// in production code.
    ForceGC,

    //======================================================================
    // Missing instructions
    //======================================================================
    // - **Runtime instrumentation**: tracing, profiling, coverage hooks.
    //======================================================================

    //======================================================================
    // Closures / function values
    //======================================================================
    // Two fused super-instructions. Both carry variable-length data and are
    // boxed so the base `MicroOp` enum stays small. The closure runtime
    // representation is a two-level heap object: a closure object that
    // points to a separate `ClosureCapturedData` object.
    //======================================================================
    /// Pack a closure. Allocates the closure object and a fresh
    /// `ClosureCapturedData` (Materialized) object, copies captured values
    /// into the latter, and writes the closure heap pointer to `dst`.
    /// **MAY TRIGGER GC** (two allocations).
    PackClosure(Box<PackClosureOp>),

    /// Call a closure. Reads the closure at `closure_src`, interleaves its
    /// captured values with the provided arguments into the callee's
    /// parameter region (using the mask and the callee's `param_slots`),
    /// then performs the standard call protocol.
    ///
    /// The first call resolves an `Unresolved` target and decodes any `Raw`
    /// captures into `MaterializedRaw`. Later calls reuse the resolved target
    /// and decoded captures. Decoding **MAY TRIGGER GC**.
    CallClosure(Box<CallClosureOp>),

    //======================================================================
    // Enums
    //======================================================================
    /// Test an enum's variant tag through a reference. `enum_ref` is a 16-byte
    /// fat pointer to the slot holding the enum's heap pointer; it is
    /// dereferenced to obtain the heap object. Writes a 1-byte boolean into
    /// `dst`: whether the u64 tag at `ENUM_TAG_OFFSET` equals `variant`.
    EnumTestTag {
        dst: FrameOffset,
        enum_ref: FrameOffset,
        variant: VariantTag,
    },

    /// Borrow a variant field through an enum reference, selecting the field's
    /// object byte offset by the runtime variant tag. `enum_ref` is a 16-byte
    /// fat pointer to the slot holding the enum's heap pointer.
    ///
    /// Reads the u64 tag at `ENUM_TAG_OFFSET`; if `offsets[tag]` is `Some(off)`,
    /// writes a field reference (fat pointer to `heap_ptr + off`) into `dst`.
    /// If `None` (the runtime variant does not declare the field), aborts with
    /// a variant mismatch (expected Move semantics).
    ///
    /// Each `off` is measured from the object's start — the `ENUM_DATA_OFFSET`
    /// tag skip is folded in when the op is constructed. Indexing by tag
    /// handles a field shared across variants that sits at different byte
    /// offsets in each. An access whose handle covers every variant, all
    /// placing the field at one fixed offset, uses the [`MicroOp::HeapBorrow`]
    /// fast path instead.
    EnumBorrowVariantFieldByTag {
        dst: FrameOffset,
        enum_ref: FrameOffset,
        // TODO(perf): the boxed slice is a separate allocation and a
        // pointer-chase + `Option` discriminant test on the hot path. For the
        // common small variant counts, an inline `[u32; N]` with a sentinel for
        // absent (offsets are ≪ `u32::MAX`) plus an explicit bounds check would
        // avoid the indirection. This is the divergent-offset path only (the
        // uniform case takes the static `enum_borrow`), so it is cold; revisit
        // if it profiles hot. Must keep `size_of::<MicroOp>() == 48`.
        offsets: Box<[Option<u32>]>,
    },

    /// Abort with a variant mismatch unless the enum at `enum_ptr` has variant
    /// tag `variant`. `enum_ptr` is the heap-pointer **value** (as consumed by
    /// `UnpackVariant`), not a reference; the tag is read at `ENUM_TAG_OFFSET`.
    /// Emitted before `UnpackVariant`'s field loads so by-value destructuring
    /// of the wrong variant aborts instead of reading another variant's bytes.
    EnumCheckVariant {
        enum_ptr: FrameOffset,
        variant: VariantTag,
    },

    /// Allocate an enum heap object, write its variant `tag` at
    /// `ENUM_TAG_OFFSET`, and store the heap pointer to `dst`. Fuses
    /// `PackVariant`'s `HeapNew` + tag store. `descriptor_id` must name an
    /// `Enum`. **MAY TRIGGER GC.**
    EnumNew {
        dst: FrameOffset,
        descriptor_id: DescriptorId,
        variant: VariantTag,
    },

    /// Read a variant field by value through an enum reference, selecting the
    /// field's object byte offset by the runtime variant tag: derefs the
    /// 16-byte `enum_ref` fat pointer to the heap object, reads the tag, and
    /// if `offsets[tag]` is `Some(off)` copies `size` bytes at byte `off`
    /// within the object into `dst`; a `None` hole (the runtime variant does
    /// not declare the field) aborts with a variant mismatch. Each `off` is
    /// measured from the object's start — the `ENUM_DATA_OFFSET` tag skip is
    /// folded in when the op is constructed. When every variant places the
    /// field at one offset, [`MicroOp::HeapReadOffset`] is used instead.
    EnumReadVariantFieldByTag {
        dst: FrameOffset,
        enum_ref: FrameOffset,
        // See `EnumBorrowVariantFieldByTag::offsets` for the boxed-slice rationale
        // and the `size_of::<MicroOp>() == 48` constraint.
        offsets: Box<[Option<u32>]>,
        size: u32,
    },

    /// Write a variant field by value through an enum reference, selecting the
    /// field's object byte offset by the runtime variant tag (symmetric
    /// counterpart to [`MicroOp::EnumReadVariantFieldByTag`]). Aborts with a
    /// variant mismatch when `offsets[tag]` is `None`. When every variant
    /// places the field at one offset, [`MicroOp::HeapWriteOffset`] is used
    /// instead.
    EnumWriteVariantFieldByTag {
        enum_ref: FrameOffset,
        offsets: Box<[Option<u32>]>,
        src: FrameOffset,
        size: u32,
    },

    /// Deep-copies the objects referenced by a freshly byte-copied value. Each
    /// non-null pointer at an offset relative to `base` is replaced in place with
    /// its copy. Emitted for owned copies of heap-backed values (`Copy`, `ReadRef`,
    /// `Read*Field`). **MAY TRIGGER GC.**
    ///
    // TODO(perf): the `OwnedPointers::Map` form allocates per-op `Vec`s for the
    // batched copy.
    DeepCopyHeapPtrs {
        base: FrameOffset,
        pointers: OwnedPointers,
    },
}

/// Owned pointer slots for [`MicroOp::DeepCopyHeapPtrs`], relative to the start of
/// the value. A vector or enum uses `OneSlot(0)`. A struct with one vector at
/// offset 8 uses `OneSlot(8)`. This form avoids allocating a map or batching the
/// roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnedPointers {
    /// Exactly one 8-byte pointer slot, at this offset.
    OneSlot(u32),
    /// The general pointer map, boxed to keep [`MicroOp`] small.
    Map(Box<PointerMap>),
}

impl OwnedPointers {
    /// Stores a single direct offset inline when the map has no nested entries.
    pub fn from_map(pointers: PointerMap) -> Self {
        match (pointers.slots(), pointers.nested()) {
            (&[offset], []) => OwnedPointers::OneSlot(offset),
            _ => OwnedPointers::Map(Box::new(pointers)),
        }
    }
}

/// Uses [`PointerMap`] notation, so `OneSlot(8)` prints as `[8]`.
impl fmt::Display for OwnedPointers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OwnedPointers::OneSlot(offset) => write!(f, "[{}]", offset),
            OwnedPointers::Map(pointers) => write!(f, "{}", pointers),
        }
    }
}

/// Write a comma-separated list of frame offsets as `[o0], [o1], ...`.
fn write_offset_list(f: &mut fmt::Formatter<'_>, offsets: &[FrameOffset]) -> fmt::Result {
    for (pos, offset) in offsets.iter().enumerate() {
        if pos > 0 {
            write!(f, ", ")?;
        }
        write!(f, "[{}]", offset.0)?;
    }
    Ok(())
}

// TODO(testing): make gas costs optional in this output. Most tests don't care about
// costs, but some want to print and assert them.
impl fmt::Display for MicroOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MicroOp::StoreImm1 { dst, imm } => {
                write!(f, "StoreImm1 [{}] <- #{}", dst.0, imm)
            },
            MicroOp::StoreImm2 { dst, imm } => {
                write!(f, "StoreImm2 [{}] <- #{}", dst.0, u16::from_le_bytes(*imm))
            },
            MicroOp::StoreImm4 { dst, imm } => {
                write!(f, "StoreImm4 [{}] <- #{}", dst.0, u32::from_le_bytes(*imm))
            },
            MicroOp::StoreImm8 { dst, imm } => {
                write!(f, "StoreImm8 [{}] <- #{}", dst.0, u64::from_le_bytes(*imm))
            },
            MicroOp::StoreImm16 { dst, imm } => {
                write!(
                    f,
                    "StoreImm16 [{}] <- #{}",
                    dst.0,
                    u128::from_le_bytes(**imm)
                )
            },
            MicroOp::StoreImm32 { dst, imm } => {
                write!(
                    f,
                    "StoreImm32 [{}] <- #{}",
                    dst.0,
                    U256::from_le_bytes(**imm)
                )
            },
            MicroOp::Move8 { dst, src } => {
                write!(f, "Move8 [{}] <- [{}]", dst.0, src.0)
            },
            MicroOp::Move { dst, src, size } => {
                write!(f, "Move({}) [{}] <- [{}]", size, dst.0, src.0)
            },
            MicroOp::AddU64 { dst, lhs, rhs } => {
                write!(f, "AddU64 [{}] <- [{}] + [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::AddU64Imm { dst, src, imm } => {
                write!(f, "AddU64Imm [{}] <- [{}] + #{}", dst.0, src.0, imm)
            },
            MicroOp::SubU64 { dst, lhs, rhs } => {
                write!(f, "SubU64 [{}] <- [{}] - [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::SubU64Imm { dst, src, imm } => {
                write!(f, "SubU64Imm [{}] <- [{}] - #{}", dst.0, src.0, imm)
            },
            MicroOp::RSubU64Imm { dst, src, imm } => {
                write!(f, "RSubU64Imm [{}] <- #{} - [{}]", dst.0, imm, src.0)
            },
            MicroOp::MulU64 { dst, lhs, rhs } => {
                write!(f, "MulU64 [{}] <- [{}] * [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::MulU64Imm { dst, src, imm } => {
                write!(f, "MulU64Imm [{}] <- [{}] * #{}", dst.0, src.0, imm)
            },
            MicroOp::DivU64 { dst, lhs, rhs } => {
                write!(f, "DivU64 [{}] <- [{}] / [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::DivU64Imm { dst, src, imm } => {
                write!(f, "DivU64Imm [{}] <- [{}] / #{}", dst.0, src.0, imm)
            },
            MicroOp::ModU64 { dst, lhs, rhs } => {
                write!(f, "ModU64 [{}] <- [{}] % [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::ModU64Imm { dst, src, imm } => {
                write!(f, "ModU64Imm [{}] <- [{}] % #{}", dst.0, src.0, imm)
            },
            MicroOp::BitAndU64 { dst, lhs, rhs } => {
                write!(f, "BitAndU64 [{}] <- [{}] & [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::BitOrU64 { dst, lhs, rhs } => {
                write!(f, "BitOrU64 [{}] <- [{}] | [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::BitXorU64 { dst, lhs, rhs } => {
                write!(f, "BitXorU64 [{}] <- [{}] ^ [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::ShlU64 { dst, lhs, rhs } => {
                write!(f, "ShlU64 [{}] <- [{}] << [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::ShlU64Imm { dst, src, imm } => {
                write!(f, "ShlU64Imm [{}] <- [{}] << #{}", dst.0, src.0, imm)
            },
            MicroOp::ShrU64 { dst, lhs, rhs } => {
                write!(f, "ShrU64 [{}] <- [{}] >> [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::ShrU64Imm { dst, src, imm } => {
                write!(f, "ShrU64Imm [{}] <- [{}] >> #{}", dst.0, src.0, imm)
            },
            MicroOp::IntAdd(op) => {
                write!(f, "IntAdd [{}] <- [{}] + {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntSub(op) => {
                write!(f, "IntSub [{}] <- [{}] - {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntMul(op) => {
                write!(f, "IntMul [{}] <- [{}] * {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntDiv(op) => {
                write!(f, "IntDiv [{}] <- [{}] / {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntMod(op) => {
                write!(f, "IntMod [{}] <- [{}] % {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntBitAnd(op) => {
                write!(f, "IntBitAnd [{}] <- [{}] & {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntBitOr(op) => {
                write!(f, "IntBitOr [{}] <- [{}] | {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntBitXor(op) => {
                write!(f, "IntBitXor [{}] <- [{}] ^ {}", op.dst.0, op.lhs.0, op.rhs)
            },
            MicroOp::IntShl(op) => write!(
                f,
                "IntShl.{} [{}] <- [{}] << {}",
                op.ty, op.dst.0, op.lhs.0, op.rhs
            ),
            MicroOp::IntShr(op) => write!(
                f,
                "IntShr.{} [{}] <- [{}] >> {}",
                op.ty, op.dst.0, op.lhs.0, op.rhs
            ),
            MicroOp::IntNegate(op) => {
                write!(f, "IntNegate.{} [{}] <- -[{}]", op.ty, op.dst.0, op.src.0)
            },
            MicroOp::IntCast(op) => write!(
                f,
                "IntCast.{}->{} [{}] <- [{}]",
                op.from, op.to, op.dst.0, op.src.0
            ),
            MicroOp::IntCmp(op) => write!(
                f,
                "IntCmp [{}] <- [{}] {} {}",
                op.dst.0, op.lhs.0, op.op, op.rhs
            ),
            MicroOp::ValueCmp(op) => {
                let rel = if op.negate { "!=" } else { "==" };
                write!(
                    f,
                    "ValueCmp [{}] <- [{}] {} [{}] : ",
                    op.dst.0, op.lhs.0, rel, op.rhs.0
                )?;
                display_type(f, op.ty)
            },
            MicroOp::ValueRefCmp(op) => {
                let rel = if op.negate { "!=" } else { "==" };
                write!(
                    f,
                    "ValueRefCmp [{}] <- *[{}] {} *[{}] : ",
                    op.dst.0, op.lhs.0, rel, op.rhs.0
                )?;
                display_type(f, op.ty)
            },
            MicroOp::BoolNot { dst, src } => {
                write!(f, "BoolNot [{}] <- ![{}]", dst.0, src.0)
            },
            MicroOp::BoolAnd { dst, lhs, rhs } => {
                write!(f, "BoolAnd [{}] <- [{}] & [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::BoolOr { dst, lhs, rhs } => {
                write!(f, "BoolOr [{}] <- [{}] | [{}]", dst.0, lhs.0, rhs.0)
            },
            MicroOp::CallByName {
                module_id,
                func_name,
                ty_args,
            }
            | MicroOp::CallByNameExempt {
                module_id,
                func_name,
                ty_args,
            } => {
                let name = if matches!(self, MicroOp::CallByName { .. }) {
                    "CallByName"
                } else {
                    "CallByNameExempt"
                };
                // SAFETY: Micro-ops are currently displayed only during execution
                // when the guard is held.
                // TODO(completeness): Have a safe display impl that takes guard.
                let module_id = unsafe { module_id.as_ref_unchecked() };
                let addr = module_id.address().short_str_lossless();
                let module_name = unsafe { module_id.name().as_ref_unchecked() };
                let func_name = unsafe { func_name.as_ref_unchecked() };
                write!(f, "{} 0x{}::{}::{}", name, addr, module_name, func_name)?;
                if !ty_args.is_empty() {
                    write!(f, "<")?;
                    display_type_list(f, *ty_args)?;
                    write!(f, ">")?;
                }
                Ok(())
            },
            MicroOp::CallByPtr { ptr } | MicroOp::CallByPtrExempt { ptr } => {
                let name = if matches!(self, MicroOp::CallByPtr { .. }) {
                    "CallByPtr"
                } else {
                    "CallByPtrExempt"
                };
                // SAFETY: Micro-ops are currently displayed only during execution
                // when the guard is held.
                // TODO(completeness): Have a safe display impl that takes guard.
                let func = unsafe { ptr.as_ref_unchecked() };
                write!(f, "{} {}", name, func.name())
            },
            MicroOp::CallNative {
                native_idx,
                ty_args,
                abi,
            } => {
                write!(f, "CallNative #{}", native_idx.0)?;
                if !ty_args.is_empty() {
                    write!(f, "<")?;
                    display_type_list(f, *ty_args)?;
                    write!(f, ">")?;
                }
                let fmt_slots = |slots: &[FrameSlot]| {
                    slots
                        .iter()
                        .map(|s| format!("({}, {})", s.offset, s.size))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                write!(
                    f,
                    " args=[{}] returns=[{}]",
                    fmt_slots(abi.args()),
                    fmt_slots(abi.returns())
                )
            },
            MicroOp::Return => {
                write!(f, "Return")
            },
            MicroOp::Abort { code } => {
                write!(f, "Abort [{}]", code.0)
            },
            MicroOp::AbortMsg { code, message } => {
                write!(f, "AbortMsg code=[{}] msg=[{}]", code.0, message.0)
            },
            MicroOp::Jump { target, gas } => {
                write!(f, "Jump @{} gas={}", target.0, gas)
            },
            MicroOp::JumpNotZeroU64 {
                target,
                src,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpNotZeroU64 @{} [{}] gas_taken={} gas_fallthrough={}",
                    target.0, src.0, gas_taken, gas_fallthrough
                )
            },
            MicroOp::JumpNotZeroByte {
                target,
                src,
                gas_taken,
                gas_fallthrough,
            } => write!(
                f,
                "JumpNotZeroByte @{} [{}] gas_taken={} gas_fallthrough={}",
                target.0, src.0, gas_taken, gas_fallthrough
            ),
            MicroOp::JumpZeroByte {
                target,
                src,
                gas_taken,
                gas_fallthrough,
            } => write!(
                f,
                "JumpZeroByte @{} [{}] gas_taken={} gas_fallthrough={}",
                target.0, src.0, gas_taken, gas_fallthrough
            ),
            MicroOp::JumpIntCmp(op) => write!(
                f,
                "JumpIntCmp @{} [{}] {} {} gas_taken={} gas_fallthrough={}",
                op.target.0, op.lhs.0, op.op, op.rhs, op.gas_taken, op.gas_fallthrough
            ),
            MicroOp::JumpValueCmp(op) => {
                let rel = if op.negate { "!=" } else { "==" };
                write!(
                    f,
                    "JumpValueCmp @{} [{}] {} [{}] : ",
                    op.target.0, op.lhs.0, rel, op.rhs.0
                )?;
                display_type(f, op.ty)?;
                write!(
                    f,
                    " gas_taken={} gas_fallthrough={}",
                    op.gas_taken, op.gas_fallthrough
                )
            },
            MicroOp::JumpValueRefCmp(op) => {
                let rel = if op.negate { "!=" } else { "==" };
                write!(
                    f,
                    "JumpValueRefCmp @{} *[{}] {} *[{}] : ",
                    op.target.0, op.lhs.0, rel, op.rhs.0
                )?;
                display_type(f, op.ty)?;
                write!(
                    f,
                    " gas_taken={} gas_fallthrough={}",
                    op.gas_taken, op.gas_fallthrough
                )
            },
            MicroOp::JumpGreaterEqualU64Imm {
                target,
                src,
                imm,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpGreaterEqualU64Imm @{} [{}] >= #{} gas_taken={} gas_fallthrough={}",
                    target.0, src.0, imm, gas_taken, gas_fallthrough
                )
            },
            MicroOp::JumpGreaterU64Imm {
                target,
                src,
                imm,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpGreaterU64Imm @{} [{}] > #{} gas_taken={} gas_fallthrough={}",
                    target.0, src.0, imm, gas_taken, gas_fallthrough
                )
            },
            MicroOp::JumpLessEqualU64Imm {
                target,
                src,
                imm,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpLessEqualU64Imm @{} [{}] <= #{} gas_taken={} gas_fallthrough={}",
                    target.0, src.0, imm, gas_taken, gas_fallthrough
                )
            },
            MicroOp::JumpLessU64 {
                target,
                lhs,
                rhs,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpLessU64 @{} [{}] < [{}] gas_taken={} gas_fallthrough={}",
                    target.0, lhs.0, rhs.0, gas_taken, gas_fallthrough
                )
            },
            MicroOp::VecNew { dst } => {
                write!(f, "VecNew [{}]", dst.0)
            },
            MicroOp::VecLen { dst, vec_ref } => {
                write!(f, "VecLen [{}] <- vec_len([{}])", dst.0, vec_ref.0)
            },
            MicroOp::VecPushBack {
                vec_ref,
                elem,
                elem_size,
                descriptor_id,
            } => {
                write!(
                    f,
                    "VecPushBack [{}].push([{}], size={}, desc={})",
                    vec_ref.0, elem.0, elem_size, descriptor_id
                )
            },
            MicroOp::VecPopBack {
                dst,
                vec_ref,
                elem_size,
            } => {
                write!(
                    f,
                    "VecPopBack [{}] <- [{}].pop(size={})",
                    dst.0, vec_ref.0, elem_size
                )
            },
            MicroOp::VecLoadElem {
                dst,
                vec_ref,
                idx,
                elem_size,
            } => {
                write!(
                    f,
                    "VecLoadElem [{}] <- [{}][[{}]] (size={})",
                    dst.0, vec_ref.0, idx.0, elem_size
                )
            },
            MicroOp::VecStoreElem {
                vec_ref,
                idx,
                src,
                elem_size,
            } => {
                write!(
                    f,
                    "VecStoreElem [{}][[{}]] <- [{}] (size={})",
                    vec_ref.0, idx.0, src.0, elem_size
                )
            },
            MicroOp::VecPack(op) => {
                write!(f, "VecPack [{}] <- [", op.dst.0)?;
                write_offset_list(f, &op.srcs)?;
                write!(f, "] (size={}, desc={})", op.elem_size, op.descriptor_id)
            },
            MicroOp::VecUnpack(op) => {
                write!(f, "VecUnpack [")?;
                write_offset_list(f, &op.dsts)?;
                write!(f, "] <- [{}] (size={})", op.src.0, op.elem_size)
            },
            MicroOp::VecSwap {
                vec_ref,
                idx_a,
                idx_b,
                elem_size,
            } => {
                write!(
                    f,
                    "VecSwap [{}][[{}]] <-> [{}][[{}]] (size={})",
                    vec_ref.0, idx_a.0, vec_ref.0, idx_b.0, elem_size
                )
            },
            MicroOp::StoreImmVec { dst, idx } => {
                write!(f, "StoreImmVec [{}] <- const[{}]", dst.0, idx.0)
            },
            MicroOp::SlotBorrow { dst, local } => {
                write!(f, "SlotBorrow [{}] <- &[{}]", dst.0, local.0)
            },
            MicroOp::VecBorrow {
                dst,
                vec_ref,
                idx,
                elem_size,
            } => {
                write!(
                    f,
                    "VecBorrow [{}] <- &[{}][[{}]] (elem_size={})",
                    dst.0, vec_ref.0, idx.0, elem_size
                )
            },
            MicroOp::HeapBorrow {
                dst,
                obj_ref,
                offset,
            } => {
                write!(f, "HeapBorrow [{}] <- &[{}]+{}", dst.0, obj_ref.0, offset)
            },
            MicroOp::ReadRef { dst, ref_ptr, size } => {
                write!(f, "ReadRef [{}] <- *[{}] (size={})", dst.0, ref_ptr.0, size)
            },
            MicroOp::WriteRef { ref_ptr, src, size } => {
                write!(
                    f,
                    "WriteRef *[{}] <- [{}] (size={})",
                    ref_ptr.0, src.0, size
                )
            },
            MicroOp::DeriveRefOffsetImm {
                dst_ref,
                src_ref,
                offset,
            } => {
                write!(
                    f,
                    "DeriveRefOffsetImm [{}] <- [{}]+{}",
                    dst_ref.0, src_ref.0, offset
                )
            },
            MicroOp::ReadRefOffset {
                dst,
                ref_ptr,
                offset,
                size,
            } => {
                write!(
                    f,
                    "ReadRefOffset [{}] <- *([{}]+{}) (size={})",
                    dst.0, ref_ptr.0, offset, size
                )
            },
            MicroOp::WriteRefOffset {
                ref_ptr,
                offset,
                src,
                size,
            } => {
                write!(
                    f,
                    "WriteRefOffset *([{}]+{}) <- [{}] (size={})",
                    ref_ptr.0, offset, src.0, size
                )
            },
            MicroOp::HeapNew { dst, descriptor_id } => {
                write!(f, "HeapNew [{}] desc={}", dst.0, descriptor_id)
            },
            MicroOp::HeapMoveFrom8 {
                dst,
                heap_ptr,
                offset,
            } => {
                write!(
                    f,
                    "HeapMoveFrom8 [{}] <- [{}]+{}",
                    dst.0, heap_ptr.0, offset
                )
            },
            MicroOp::HeapMoveFrom {
                dst,
                heap_ptr,
                offset,
                size,
            } => {
                write!(
                    f,
                    "HeapMoveFrom [{}] <- [{}]+{} (size={})",
                    dst.0, heap_ptr.0, offset, size
                )
            },
            MicroOp::HeapMoveTo8 {
                heap_ptr,
                offset,
                src,
            } => {
                write!(f, "HeapMoveTo8 [{}]+{} <- [{}]", heap_ptr.0, offset, src.0)
            },
            MicroOp::HeapMoveToImm8 {
                heap_ptr,
                offset,
                imm,
            } => {
                write!(f, "HeapMoveToImm8 [{}]+{} <- #{}", heap_ptr.0, offset, imm)
            },
            MicroOp::HeapMoveTo {
                heap_ptr,
                offset,
                src,
                size,
            } => {
                write!(
                    f,
                    "HeapMoveTo [{}]+{} <- [{}] (size={})",
                    heap_ptr.0, offset, src.0, size
                )
            },
            MicroOp::StoreRandomU64 { dst } => {
                write!(f, "StoreRandomU64 [{}]", dst.0)
            },
            MicroOp::JumpLessU64Imm {
                target,
                src,
                imm,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpLessU64Imm @{} [{}] < #{} gas_taken={} gas_fallthrough={}",
                    target.0, src.0, imm, gas_taken, gas_fallthrough
                )
            },
            MicroOp::JumpGreaterEqualU64 {
                target,
                lhs,
                rhs,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpGreaterEqualU64 @{} [{}] >= [{}] gas_taken={} gas_fallthrough={}",
                    target.0, lhs.0, rhs.0, gas_taken, gas_fallthrough
                )
            },
            MicroOp::JumpNotEqualU64 {
                target,
                lhs,
                rhs,
                gas_taken,
                gas_fallthrough,
            } => {
                write!(
                    f,
                    "JumpNotEqualU64 @{} [{}] != [{}] gas_taken={} gas_fallthrough={}",
                    target.0, lhs.0, rhs.0, gas_taken, gas_fallthrough
                )
            },
            MicroOp::ForceGC => {
                write!(f, "ForceGC")
            },
            MicroOp::PackClosure(op) => {
                write!(
                    f,
                    "PackClosure [{}] <- func_ref={}, mask={}, persistent={}, captured_desc=",
                    op.dst.0, op.func_ref, op.mask, op.persistent
                )?;
                match op.captured_data_descriptor_id {
                    Some(id) => write!(f, "{}", id)?,
                    None => write!(f, "<none>")?,
                }
                write!(f, ", captured=[")?;
                for (i, slot) in op.captured.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "[{}]({})", slot.offset.0, slot.size)?;
                }
                write!(f, "]")
            },
            MicroOp::CallClosure(op) => {
                write!(
                    f,
                    "CallClosure closure=[{}], provided_args=[",
                    op.closure_src.0
                )?;
                for (i, slot) in op.provided_args.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "[{}]({})", slot.offset.0, slot.size)?;
                }
                write!(f, "]")
            },
            MicroOp::Exists { addr, ty, dst } => {
                write!(f, "Exists<")?;
                display_type(f, *ty)?;
                write!(f, "> [{}] <- addr=[{}], ty=", dst.0, addr.0)
            },
            MicroOp::BorrowGlobal { addr, ty, dst } => {
                write!(f, "BorrowGlobal<")?;
                display_type(f, *ty)?;
                write!(f, "> [{}] <- addr=[{}], ty=", dst.0, addr.0)
            },
            MicroOp::BorrowGlobalMut { addr, ty, dst } => {
                write!(f, "BorrowGlobalMut<")?;
                display_type(f, *ty)?;
                write!(f, "> [{}] <- addr=[{}], ty=", dst.0, addr.0)
            },
            MicroOp::MoveFrom { addr, ty, dst } => {
                write!(f, "MoveFrom<")?;
                display_type(f, *ty)?;
                write!(f, "> [{}] <- addr=[{}], ty=", dst.0, addr.0)
            },
            MicroOp::MoveTo {
                signer_ref,
                ty,
                src,
            } => {
                write!(f, "MoveTo<")?;
                display_type(f, *ty)?;
                write!(f, "> signer=[{}], src=[{}]", signer_ref.0, src.0)
            },
            MicroOp::EnumTestTag {
                dst,
                enum_ref,
                variant,
            } => {
                write!(
                    f,
                    "EnumTestTag [{}] <- (*[{}]).tag == #{}",
                    dst.0, enum_ref.0, variant
                )
            },
            MicroOp::EnumBorrowVariantFieldByTag {
                dst,
                enum_ref,
                offsets,
            } => {
                write!(
                    f,
                    "EnumBorrowVariantFieldByTag [{}] <- &(*[{}]) by tag {:?}",
                    dst.0, enum_ref.0, offsets
                )
            },
            MicroOp::EnumCheckVariant { enum_ptr, variant } => {
                write!(
                    f,
                    "EnumCheckVariant assert [{}].tag == #{}",
                    enum_ptr.0, variant
                )
            },
            MicroOp::EnumNew {
                dst,
                descriptor_id,
                variant,
            } => {
                write!(
                    f,
                    "EnumNew [{}] desc={} tag #{}",
                    dst.0, descriptor_id, variant
                )
            },
            MicroOp::HeapReadOffset {
                dst,
                obj_ref,
                offset,
                size,
            } => {
                write!(
                    f,
                    "HeapReadOffset({}) [{}] <- (*[{}]).{}",
                    size, dst.0, obj_ref.0, offset
                )
            },
            MicroOp::HeapWriteOffset {
                obj_ref,
                offset,
                src,
                size,
            } => {
                write!(
                    f,
                    "HeapWriteOffset({}) (*[{}]).{} <- [{}]",
                    size, obj_ref.0, offset, src.0
                )
            },
            MicroOp::EnumReadVariantFieldByTag {
                dst,
                enum_ref,
                offsets,
                size,
            } => {
                write!(
                    f,
                    "EnumReadVariantFieldByTag({}) [{}] <- (*[{}]) by tag {:?}",
                    size, dst.0, enum_ref.0, offsets
                )
            },
            MicroOp::EnumWriteVariantFieldByTag {
                enum_ref,
                offsets,
                src,
                size,
            } => {
                write!(
                    f,
                    "EnumWriteVariantFieldByTag({}) (*[{}]) <- [{}] by tag {:?}",
                    size, enum_ref.0, src.0, offsets
                )
            },
            MicroOp::DeepCopyHeapPtrs { base, pointers } => {
                write!(
                    f,
                    "DeepCopyHeapPtrs [{}] deep-copy ptrs at {}",
                    base.0, pointers
                )
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Constructor helpers for the re-compiler
// ---------------------------------------------------------------------------

/// Size of the per-frame metadata section: `(saved_pc, saved_fp, func_id)`.
pub const FRAME_METADATA_SIZE: usize = 24;

/// Allocation overhead per heap object — the number of bytes the bump
/// allocator reserves *before* the data region for the
/// `[descriptor_id: u32 | size_in_bytes: u32]` header. The header pair
/// always sits in the last 8 bytes of this reservation (at `obj_ptr - 8`
/// and `obj_ptr - 4`); any additional bytes are padding so the data start
/// remains [`MAX_ALIGN`]-aligned.
///
/// Tying `OBJECT_HEADER_SIZE` to [`MAX_ALIGN`] is what keeps both
/// invariants (header-aligned, data-aligned) automatic as [`MAX_ALIGN`]
/// grows: a future bump to 16 expands the reservation without changing
/// any per-type layout constant below.
pub const OBJECT_HEADER_SIZE: usize = MAX_ALIGN;

const _: () = {
    // The header pair (`desc_id: u32 + size: u32`) needs the last 8 bytes
    // of the reservation. Cannot be less.
    assert!(OBJECT_HEADER_SIZE >= 8);
    // Data start = header start + OBJECT_HEADER_SIZE; needs to land on a
    // `MAX_ALIGN` boundary.
    assert!(OBJECT_HEADER_SIZE.is_multiple_of(MAX_ALIGN));
};

/// Offset of the variant tag (u64) within an enum object.
pub const ENUM_TAG_OFFSET: usize = 0;

/// Offset where enum variant field data begins (after the tag).
pub const ENUM_DATA_OFFSET: usize = 8;

/// Offset of the `length` field within a vector object's data region.
/// Vectors put the length at the very start of the data region; element 0
/// begins at [`VEC_DATA_OFFSET`].
pub const VEC_LENGTH_OFFSET: usize = 0;

/// Offset where vector element data begins (after the `length` field).
/// Capacity is not stored; it is derived from the header's `size_in_bytes`
/// field: `capacity = (size_in_bytes - OBJECT_HEADER_SIZE - VEC_DATA_OFFSET) / elem_size`.
pub const VEC_DATA_OFFSET: usize = 8;

// Element 0 must land on a `MAX_ALIGN`-aligned offset so any element type
// (whose alignment is ≤ `MAX_ALIGN`) is naturally aligned.
const _: () = assert!(VEC_DATA_OFFSET.is_multiple_of(MAX_ALIGN));

// ---------------------------------------------------------------------------
// Closure object layout
// ---------------------------------------------------------------------------
//
// Closure object (heap-allocated, fixed data-region size):
//
//   [func_ref(16)] [mask(8)] [captured_data_ptr(8)]  = 32 bytes
//
// Offsets below are relative to the data start (the object pointer). The
// 8-byte header lives at `obj_ptr - 8`; allocator bookkeeping is hidden
// from per-type layouts.
//
// The 16-byte `func_ref` region has the following layout:
//     offset 0:  target tag (u8, 0 = Resolved, 1 = Unresolved)
//     offset 1:  closure flags (u8)
//     offset 2:  padding (6 bytes)
//     offset 8:  pointer to `Function` (Resolved) or `FunctionRef` (Unresolved)
//
// The flags byte describes the closure, not its target, so resolving an
// `Unresolved` func-ref leaves it unchanged.

/// Byte length of the closure object's inline `func_ref` region.
pub const CLOSURE_FUNC_REF_SIZE: usize = 16;

/// Offset of the `func_ref` field within a closure heap object's data region.
pub const CLOSURE_FUNC_REF_OFFSET: usize = 0;

/// Offset of the `mask` field within a closure heap object.
pub const CLOSURE_MASK_OFFSET: usize = CLOSURE_FUNC_REF_OFFSET + CLOSURE_FUNC_REF_SIZE; // 16

/// Offset of the `captured_data_ptr` field within a closure heap object.
/// The GC traces this slot (heap pointer to the `ClosureCapturedData` object).
pub const CLOSURE_CAPTURED_DATA_PTR_OFFSET: usize = CLOSURE_MASK_OFFSET + 8; // 24

/// Size of a closure heap object's data region (the header is separate).
pub const CLOSURE_DATA_SIZE: usize = CLOSURE_CAPTURED_DATA_PTR_OFFSET + 8; // 32

// Offsets within the `func_ref` region.
/// Byte offset of the tag within `func_ref`.
pub const FUNC_REF_TAG_OFFSET: usize = 0;
/// Byte offset of the payload within `func_ref`.
pub const FUNC_REF_PAYLOAD_OFFSET: usize = 8;

/// Byte offset of the closure flags (`u8`) within a closure heap object.
pub const CLOSURE_FLAGS_OFFSET: usize = CLOSURE_FUNC_REF_OFFSET + 1;

/// Closure flag: the target is persistent, so the closure can be serialized.
/// Set for every closure decoded from storage.
pub const CLOSURE_FLAG_PERSISTENT: u8 = 1;

/// `ClosureFuncRef::Resolved` tag value.
pub const FUNC_REF_TAG_RESOLVED: u8 = 0;
/// `ClosureFuncRef::Unresolved` tag value. Payload is a thin
/// `InternedFunctionRef` pointer resolved lazily at call time.
pub const FUNC_REF_TAG_UNRESOLVED: u8 = 1;

// ---------------------------------------------------------------------------
// ClosureCapturedData object layout
// ---------------------------------------------------------------------------
//
//   Data region: [tag: u8 @ 0] [pad(3)] [values_size: u32 @ 4]
//                [blob_size: u32 @ 8] [layout_id: u32 @ 12]
//                [captured values @ 16, packed in param order]
//                [blob @ 16 + values_size]
//
// Offsets below are relative to the data start (the object pointer). The
// 8-byte header lives at `obj_ptr - 8`.
//
// Captured values are packed tightly, in the order of their parameter
// positions (i.e. ascending `i` where `mask.is_captured(i)` is true).
// Total count is implied by `mask.captured_count()`. Individual sizes are
// read from the target function's `param_slots` at call time.
//
// The blob is the verbatim `(layout, value)*` tail of a deserialized
// closure's wire encoding. Re-serializing it reproduces the layouts the
// value was stored under, which may predate the current module version.

/// Byte offset of the tag (u8) within a `ClosureCapturedData` heap object.
pub const CAPTURED_DATA_TAG_OFFSET: usize = 0;

/// Byte offset of the exact captured values-region size (`u32`) within the
/// captured-data object's prefix.
pub const CAPTURED_DATA_VALUES_SIZE_OFFSET: usize = 4;

/// Byte offset of the trailing wire blob's byte width (`u32`). Zero when the
/// object holds no blob.
pub const CAPTURED_DATA_BLOB_SIZE_OFFSET: usize = 8;

/// Byte offset of the `LayoutId` (`u32`) of the captured values. Set only under
/// the `Materialized` tag.
pub const CAPTURED_DATA_LAYOUT_ID_OFFSET: usize = 12;

/// Byte offset where captured values begin (after the header).
pub const CAPTURED_DATA_VALUES_OFFSET: usize = 16;

// Captured values are laid out at their natural alignment from here, so the
// region must start `MAX_ALIGN`-aligned for the widest capture to land right.
const _: () = assert!(CAPTURED_DATA_VALUES_OFFSET.is_multiple_of(MAX_ALIGN));

/// `ClosureCapturedData::Materialized` tag value. The captured values are laid
/// out flat in the values region and there is no blob.
pub const CAPTURED_DATA_TAG_MATERIALIZED: u8 = 0;

/// `ClosureCapturedData::Raw` tag value. The object holds only the blob: the
/// captures are still wire bytes and the values region is empty.
pub const CAPTURED_DATA_TAG_RAW: u8 = 1;

/// `ClosureCapturedData::MaterializedRaw` tag value. The object holds both the
/// decoded values and the blob they were decoded from. The first `CallClosure`
/// on a `Raw` closure produces it, so later calls read the values directly and
/// serialization still reproduces the stored bytes.
pub const CAPTURED_DATA_TAG_MATERIALIZED_RAW: u8 = 2;

/// Places the next captured value of `(size, align)` after `cursor` bytes at its
/// natural alignment, returning `(value_offset, next_cursor)`. The values region
/// is 8-aligned and pointer-bearing types are ≥ 8-aligned, so natural alignment
/// keeps every captured pointer 8-aligned for the GC.
///
/// Single source of truth for the captured-data layout: all producers and
/// consumers must use it so written offsets, pointer offsets, and read offsets
/// agree.
pub fn next_captured_value_offset(cursor: usize, size: usize, align: usize) -> (usize, usize) {
    let offset = align_up(cursor, align);
    (offset, offset + size)
}

/// Total byte width of a captured-data values region holding `slots` (each a
/// `(size, align)` pair) laid out via [`next_captured_value_offset`]. The
/// size-only companion to that helper, for callers that need the region size
/// without the per-value offsets.
pub fn captured_values_size(slots: impl IntoIterator<Item = (u32, u32)>) -> u32 {
    let mut cursor = 0usize;
    for (size, align) in slots {
        (_, cursor) = next_captured_value_offset(cursor, size as usize, align as usize);
    }
    cursor as u32
}

impl MicroOp {
    /// Returns `true` if the dispatch loop can continue at `pc + 1` after this
    /// op within the current frame. False for an op that always leaves the
    /// function or jumps. Calls fall through, since they return to `pc + 1`.
    pub fn falls_through(&self) -> bool {
        match self {
            MicroOp::Return
            | MicroOp::Abort { .. }
            | MicroOp::AbortMsg { .. }
            | MicroOp::Jump { .. } => false,
            MicroOp::StoreImm1 { .. }
            | MicroOp::StoreImm2 { .. }
            | MicroOp::StoreImm4 { .. }
            | MicroOp::StoreImm8 { .. }
            | MicroOp::StoreImm16 { .. }
            | MicroOp::StoreImm32 { .. }
            | MicroOp::Move8 { .. }
            | MicroOp::Move { .. }
            | MicroOp::AddU64 { .. }
            | MicroOp::AddU64Imm { .. }
            | MicroOp::SubU64 { .. }
            | MicroOp::SubU64Imm { .. }
            | MicroOp::RSubU64Imm { .. }
            | MicroOp::MulU64 { .. }
            | MicroOp::MulU64Imm { .. }
            | MicroOp::DivU64 { .. }
            | MicroOp::DivU64Imm { .. }
            | MicroOp::ModU64 { .. }
            | MicroOp::ModU64Imm { .. }
            | MicroOp::BitAndU64 { .. }
            | MicroOp::BitOrU64 { .. }
            | MicroOp::BitXorU64 { .. }
            | MicroOp::ShlU64 { .. }
            | MicroOp::ShlU64Imm { .. }
            | MicroOp::ShrU64 { .. }
            | MicroOp::ShrU64Imm { .. }
            | MicroOp::IntAdd(_)
            | MicroOp::IntSub(_)
            | MicroOp::IntMul(_)
            | MicroOp::IntDiv(_)
            | MicroOp::IntMod(_)
            | MicroOp::IntBitAnd(_)
            | MicroOp::IntBitOr(_)
            | MicroOp::IntBitXor(_)
            | MicroOp::IntShl(_)
            | MicroOp::IntShr(_)
            | MicroOp::IntNegate(_)
            | MicroOp::IntCast(_)
            | MicroOp::IntCmp(_)
            | MicroOp::ValueCmp(_)
            | MicroOp::ValueRefCmp(_)
            | MicroOp::BoolNot { .. }
            | MicroOp::BoolAnd { .. }
            | MicroOp::BoolOr { .. }
            | MicroOp::CallByName { .. }
            | MicroOp::CallByNameExempt { .. }
            | MicroOp::CallByPtr { .. }
            | MicroOp::CallByPtrExempt { .. }
            | MicroOp::CallNative { .. }
            | MicroOp::JumpNotZeroU64 { .. }
            | MicroOp::JumpNotZeroByte { .. }
            | MicroOp::JumpZeroByte { .. }
            | MicroOp::JumpIntCmp(_)
            | MicroOp::JumpValueCmp(_)
            | MicroOp::JumpValueRefCmp(_)
            | MicroOp::JumpGreaterEqualU64Imm { .. }
            | MicroOp::JumpLessU64Imm { .. }
            | MicroOp::JumpGreaterU64Imm { .. }
            | MicroOp::JumpLessEqualU64Imm { .. }
            | MicroOp::JumpLessU64 { .. }
            | MicroOp::JumpGreaterEqualU64 { .. }
            | MicroOp::JumpNotEqualU64 { .. }
            | MicroOp::VecNew { .. }
            | MicroOp::VecLen { .. }
            | MicroOp::VecPushBack { .. }
            | MicroOp::VecPopBack { .. }
            | MicroOp::VecLoadElem { .. }
            | MicroOp::VecStoreElem { .. }
            | MicroOp::VecPack(_)
            | MicroOp::VecUnpack(_)
            | MicroOp::VecSwap { .. }
            | MicroOp::StoreImmVec { .. }
            | MicroOp::SlotBorrow { .. }
            | MicroOp::VecBorrow { .. }
            | MicroOp::HeapBorrow { .. }
            | MicroOp::ReadRef { .. }
            | MicroOp::WriteRef { .. }
            | MicroOp::HeapReadOffset { .. }
            | MicroOp::HeapWriteOffset { .. }
            | MicroOp::DeriveRefOffsetImm { .. }
            | MicroOp::ReadRefOffset { .. }
            | MicroOp::WriteRefOffset { .. }
            | MicroOp::HeapNew { .. }
            | MicroOp::HeapMoveFrom8 { .. }
            | MicroOp::HeapMoveFrom { .. }
            | MicroOp::HeapMoveTo8 { .. }
            | MicroOp::HeapMoveToImm8 { .. }
            | MicroOp::HeapMoveTo { .. }
            | MicroOp::Exists { .. }
            | MicroOp::BorrowGlobal { .. }
            | MicroOp::BorrowGlobalMut { .. }
            | MicroOp::MoveFrom { .. }
            | MicroOp::MoveTo { .. }
            | MicroOp::StoreRandomU64 { .. }
            | MicroOp::ForceGC
            | MicroOp::PackClosure(_)
            | MicroOp::CallClosure(_)
            | MicroOp::EnumTestTag { .. }
            | MicroOp::EnumBorrowVariantFieldByTag { .. }
            | MicroOp::EnumCheckVariant { .. }
            | MicroOp::EnumNew { .. }
            | MicroOp::EnumReadVariantFieldByTag { .. }
            | MicroOp::EnumWriteVariantFieldByTag { .. }
            | MicroOp::DeepCopyHeapPtrs { .. } => true,
        }
    }

    /// The type whose values this op compares, for the four value comparison
    /// ops. For the reference forms it is the type of the pointees.
    pub fn compared_type(&self) -> Option<InternedType> {
        match self {
            MicroOp::ValueCmp(op) => Some(op.ty),
            MicroOp::ValueRefCmp(op) => Some(op.ty),
            MicroOp::JumpValueCmp(op) => Some(op.ty),
            MicroOp::JumpValueRefCmp(op) => Some(op.ty),
            MicroOp::Return
            | MicroOp::Abort { .. }
            | MicroOp::AbortMsg { .. }
            | MicroOp::Jump { .. }
            | MicroOp::StoreImm1 { .. }
            | MicroOp::StoreImm2 { .. }
            | MicroOp::StoreImm4 { .. }
            | MicroOp::StoreImm8 { .. }
            | MicroOp::StoreImm16 { .. }
            | MicroOp::StoreImm32 { .. }
            | MicroOp::Move8 { .. }
            | MicroOp::Move { .. }
            | MicroOp::AddU64 { .. }
            | MicroOp::AddU64Imm { .. }
            | MicroOp::SubU64 { .. }
            | MicroOp::SubU64Imm { .. }
            | MicroOp::RSubU64Imm { .. }
            | MicroOp::MulU64 { .. }
            | MicroOp::MulU64Imm { .. }
            | MicroOp::DivU64 { .. }
            | MicroOp::DivU64Imm { .. }
            | MicroOp::ModU64 { .. }
            | MicroOp::ModU64Imm { .. }
            | MicroOp::BitAndU64 { .. }
            | MicroOp::BitOrU64 { .. }
            | MicroOp::BitXorU64 { .. }
            | MicroOp::ShlU64 { .. }
            | MicroOp::ShlU64Imm { .. }
            | MicroOp::ShrU64 { .. }
            | MicroOp::ShrU64Imm { .. }
            | MicroOp::IntAdd(_)
            | MicroOp::IntSub(_)
            | MicroOp::IntMul(_)
            | MicroOp::IntDiv(_)
            | MicroOp::IntMod(_)
            | MicroOp::IntBitAnd(_)
            | MicroOp::IntBitOr(_)
            | MicroOp::IntBitXor(_)
            | MicroOp::IntShl(_)
            | MicroOp::IntShr(_)
            | MicroOp::IntNegate(_)
            | MicroOp::IntCast(_)
            | MicroOp::IntCmp(_)
            | MicroOp::BoolNot { .. }
            | MicroOp::BoolAnd { .. }
            | MicroOp::BoolOr { .. }
            | MicroOp::CallByName { .. }
            | MicroOp::CallByNameExempt { .. }
            | MicroOp::CallByPtr { .. }
            | MicroOp::CallByPtrExempt { .. }
            | MicroOp::CallNative { .. }
            | MicroOp::JumpNotZeroU64 { .. }
            | MicroOp::JumpNotZeroByte { .. }
            | MicroOp::JumpZeroByte { .. }
            | MicroOp::JumpIntCmp(_)
            | MicroOp::JumpGreaterEqualU64Imm { .. }
            | MicroOp::JumpLessU64Imm { .. }
            | MicroOp::JumpGreaterU64Imm { .. }
            | MicroOp::JumpLessEqualU64Imm { .. }
            | MicroOp::JumpLessU64 { .. }
            | MicroOp::JumpGreaterEqualU64 { .. }
            | MicroOp::JumpNotEqualU64 { .. }
            | MicroOp::VecNew { .. }
            | MicroOp::VecLen { .. }
            | MicroOp::VecPushBack { .. }
            | MicroOp::VecPopBack { .. }
            | MicroOp::VecLoadElem { .. }
            | MicroOp::VecStoreElem { .. }
            | MicroOp::VecPack(_)
            | MicroOp::VecUnpack(_)
            | MicroOp::VecSwap { .. }
            | MicroOp::StoreImmVec { .. }
            | MicroOp::SlotBorrow { .. }
            | MicroOp::VecBorrow { .. }
            | MicroOp::HeapBorrow { .. }
            | MicroOp::ReadRef { .. }
            | MicroOp::WriteRef { .. }
            | MicroOp::HeapReadOffset { .. }
            | MicroOp::HeapWriteOffset { .. }
            | MicroOp::DeriveRefOffsetImm { .. }
            | MicroOp::ReadRefOffset { .. }
            | MicroOp::WriteRefOffset { .. }
            | MicroOp::HeapNew { .. }
            | MicroOp::HeapMoveFrom8 { .. }
            | MicroOp::HeapMoveFrom { .. }
            | MicroOp::HeapMoveTo8 { .. }
            | MicroOp::HeapMoveToImm8 { .. }
            | MicroOp::HeapMoveTo { .. }
            | MicroOp::Exists { .. }
            | MicroOp::BorrowGlobal { .. }
            | MicroOp::BorrowGlobalMut { .. }
            | MicroOp::MoveFrom { .. }
            | MicroOp::MoveTo { .. }
            | MicroOp::StoreRandomU64 { .. }
            | MicroOp::ForceGC
            | MicroOp::PackClosure(_)
            | MicroOp::CallClosure(_)
            | MicroOp::EnumTestTag { .. }
            | MicroOp::EnumBorrowVariantFieldByTag { .. }
            | MicroOp::EnumCheckVariant { .. }
            | MicroOp::EnumNew { .. }
            | MicroOp::EnumReadVariantFieldByTag { .. }
            | MicroOp::EnumWriteVariantFieldByTag { .. }
            | MicroOp::DeepCopyHeapPtrs { .. } => None,
        }
    }

    /// Returns `true` if this op can trigger GC in the current frame.
    pub fn is_allocating(&self) -> bool {
        match self {
            // Allocating: may trigger GC.
            MicroOp::HeapNew { .. }
            | MicroOp::EnumNew { .. }
            | MicroOp::VecPushBack { .. }
            | MicroOp::VecPack(_)
            | MicroOp::StoreImmVec { .. }
            | MicroOp::PackClosure(_)
            // Calling a closure whose captures are still wire bytes decodes
            // them into a fresh captured-data object first.
            | MicroOp::CallClosure(_)
            | MicroOp::BorrowGlobalMut { .. }
            | MicroOp::MoveFrom { .. }
            | MicroOp::DeepCopyHeapPtrs { .. }
            | MicroOp::ForceGC => true,

            // Non-allocating.
            MicroOp::StoreImm1 { .. }
            | MicroOp::StoreImm2 { .. }
            | MicroOp::StoreImm4 { .. }
            | MicroOp::StoreImm8 { .. }
            | MicroOp::StoreImm16 { .. }
            | MicroOp::StoreImm32 { .. }
            | MicroOp::Move8 { .. }
            | MicroOp::Move { .. }
            | MicroOp::AddU64 { .. }
            | MicroOp::AddU64Imm { .. }
            | MicroOp::SubU64 { .. }
            | MicroOp::SubU64Imm { .. }
            | MicroOp::RSubU64Imm { .. }
            | MicroOp::MulU64 { .. }
            | MicroOp::MulU64Imm { .. }
            | MicroOp::DivU64 { .. }
            | MicroOp::DivU64Imm { .. }
            | MicroOp::ModU64 { .. }
            | MicroOp::ModU64Imm { .. }
            | MicroOp::BitAndU64 { .. }
            | MicroOp::BitOrU64 { .. }
            | MicroOp::BitXorU64 { .. }
            | MicroOp::ShlU64 { .. }
            | MicroOp::ShlU64Imm { .. }
            | MicroOp::ShrU64 { .. }
            | MicroOp::ShrU64Imm { .. }
            | MicroOp::CallByName { .. }
            | MicroOp::CallByNameExempt { .. }
            | MicroOp::CallByPtr { .. }
            | MicroOp::CallByPtrExempt { .. }
            | MicroOp::CallNative { .. }
            | MicroOp::Return
            | MicroOp::Jump { .. }
            | MicroOp::JumpNotZeroU64 { .. }
            | MicroOp::JumpNotZeroByte { .. }
            | MicroOp::JumpZeroByte { .. }
            | MicroOp::JumpIntCmp(_)
            | MicroOp::JumpValueCmp(_)
            | MicroOp::JumpValueRefCmp(_)
            | MicroOp::JumpGreaterEqualU64Imm { .. }
            | MicroOp::JumpLessU64Imm { .. }
            | MicroOp::JumpGreaterU64Imm { .. }
            | MicroOp::JumpLessEqualU64Imm { .. }
            | MicroOp::JumpLessU64 { .. }
            | MicroOp::JumpGreaterEqualU64 { .. }
            | MicroOp::JumpNotEqualU64 { .. }
            | MicroOp::Abort { .. }
            | MicroOp::AbortMsg { .. }
            | MicroOp::VecNew { .. }
            | MicroOp::VecLen { .. }
            | MicroOp::VecPopBack { .. }
            | MicroOp::VecLoadElem { .. }
            | MicroOp::VecStoreElem { .. }
            | MicroOp::VecUnpack(_)
            | MicroOp::VecSwap { .. }
            | MicroOp::SlotBorrow { .. }
            | MicroOp::VecBorrow { .. }
            | MicroOp::HeapBorrow { .. }
            | MicroOp::ReadRef { .. }
            | MicroOp::WriteRef { .. }
            | MicroOp::DeriveRefOffsetImm { .. }
            | MicroOp::ReadRefOffset { .. }
            | MicroOp::WriteRefOffset { .. }
            | MicroOp::HeapMoveFrom8 { .. }
            | MicroOp::HeapMoveFrom { .. }
            | MicroOp::HeapMoveTo8 { .. }
            | MicroOp::HeapMoveToImm8 { .. }
            | MicroOp::HeapMoveTo { .. }
            | MicroOp::StoreRandomU64 { .. }
            | MicroOp::IntAdd(_)
            | MicroOp::IntSub(_)
            | MicroOp::IntMul(_)
            | MicroOp::IntDiv(_)
            | MicroOp::IntMod(_)
            | MicroOp::IntBitAnd(_)
            | MicroOp::IntBitOr(_)
            | MicroOp::IntBitXor(_)
            | MicroOp::IntShl(_)
            | MicroOp::IntShr(_)
            | MicroOp::IntNegate(_)
            | MicroOp::IntCast(_)
            | MicroOp::Exists { .. }
            | MicroOp::BorrowGlobal { .. }
            | MicroOp::MoveTo { .. }
            | MicroOp::IntCmp(_)
            | MicroOp::ValueCmp(_)
            | MicroOp::ValueRefCmp(_)
            | MicroOp::BoolNot { .. }
            | MicroOp::BoolAnd { .. }
            | MicroOp::BoolOr { .. }
            | MicroOp::EnumTestTag { .. }
            | MicroOp::EnumBorrowVariantFieldByTag { .. }
            | MicroOp::EnumCheckVariant { .. }
            | MicroOp::HeapReadOffset { .. }
            | MicroOp::HeapWriteOffset { .. }
            | MicroOp::EnumReadVariantFieldByTag { .. }
            | MicroOp::EnumWriteVariantFieldByTag { .. } => false,
        }
    }

    // ----- Struct helpers -----
    //
    // Field offsets are byte offsets within the struct's data region, which
    // is exactly what each Heap* op's `offset` field already names — the
    // header lives at a negative offset and is invisible to per-type
    // layouts.
    //
    // ----- Enum helpers (variant fields live after the 8-byte tag) -----

    pub fn enum_load8(heap_ptr: FrameOffset, field_offset: u32, dst: FrameOffset) -> Self {
        MicroOp::HeapMoveFrom8 {
            dst,
            heap_ptr,
            offset: ENUM_DATA_OFFSET as u32 + field_offset,
        }
    }

    pub fn enum_load(
        heap_ptr: FrameOffset,
        field_offset: u32,
        dst: FrameOffset,
        size: u32,
    ) -> Self {
        MicroOp::HeapMoveFrom {
            dst,
            heap_ptr,
            offset: ENUM_DATA_OFFSET as u32 + field_offset,
            size,
        }
    }

    pub fn enum_store8(heap_ptr: FrameOffset, field_offset: u32, src: FrameOffset) -> Self {
        MicroOp::HeapMoveTo8 {
            heap_ptr,
            offset: ENUM_DATA_OFFSET as u32 + field_offset,
            src,
        }
    }

    pub fn enum_store(
        heap_ptr: FrameOffset,
        field_offset: u32,
        src: FrameOffset,
        size: u32,
    ) -> Self {
        MicroOp::HeapMoveTo {
            heap_ptr,
            offset: ENUM_DATA_OFFSET as u32 + field_offset,
            src,
            size,
        }
    }

    pub fn enum_borrow(obj_ref: FrameOffset, field_offset: u32, dst: FrameOffset) -> Self {
        MicroOp::HeapBorrow {
            dst,
            obj_ref,
            offset: ENUM_DATA_OFFSET as u32 + field_offset,
        }
    }

    pub fn enum_test_tag(enum_ref: FrameOffset, variant: VariantTag, dst: FrameOffset) -> Self {
        MicroOp::EnumTestTag {
            dst,
            enum_ref,
            variant,
        }
    }

    /// Shift each present data-region-relative offset by [`ENUM_DATA_OFFSET`] to
    /// a full object-relative offset; `None` holes (variants lacking the field)
    /// pass through.
    fn to_object_relative_offsets(data_relative_offsets: &[Option<u32>]) -> Box<[Option<u32>]> {
        data_relative_offsets
            .iter()
            .map(|maybe_offset| maybe_offset.map(|offset| ENUM_DATA_OFFSET as u32 + offset))
            .collect()
    }

    /// Tag-dispatched variant-field borrow. `data_relative_offsets[tag]` is the
    /// field's data-region-relative offset in that variant, or `None` if the
    /// variant does not declare the field (borrowing it aborts). Offsets are
    /// shifted by `ENUM_DATA_OFFSET` to full object-relative offsets, matching
    /// `enum_borrow`.
    pub fn enum_borrow_variant_field_by_tag(
        enum_ref: FrameOffset,
        data_relative_offsets: &[Option<u32>],
        dst: FrameOffset,
    ) -> Self {
        MicroOp::EnumBorrowVariantFieldByTag {
            dst,
            enum_ref,
            offsets: Self::to_object_relative_offsets(data_relative_offsets),
        }
    }

    pub fn enum_check_variant(enum_ptr: FrameOffset, variant: VariantTag) -> Self {
        MicroOp::EnumCheckVariant { enum_ptr, variant }
    }

    pub fn enum_new(dst: FrameOffset, descriptor_id: DescriptorId, variant: u16) -> Self {
        MicroOp::EnumNew {
            dst,
            descriptor_id,
            variant: variant as u64,
        }
    }

    /// Uniform-offset variant-field read by value. `field_offset` is
    /// data-region-relative and shifted by `ENUM_DATA_OFFSET` to a full
    /// object-relative offset, matching [`MicroOp::enum_borrow`].
    pub fn enum_read_variant_field(
        obj_ref: FrameOffset,
        field_offset: u32,
        dst: FrameOffset,
        size: u32,
    ) -> Self {
        MicroOp::HeapReadOffset {
            dst,
            obj_ref,
            offset: ENUM_DATA_OFFSET as u32 + field_offset,
            size,
        }
    }

    /// Uniform-offset variant-field write by value; offset handling mirrors
    /// [`MicroOp::enum_read_variant_field`].
    pub fn enum_write_variant_field(
        obj_ref: FrameOffset,
        field_offset: u32,
        src: FrameOffset,
        size: u32,
    ) -> Self {
        MicroOp::HeapWriteOffset {
            obj_ref,
            offset: ENUM_DATA_OFFSET as u32 + field_offset,
            src,
            size,
        }
    }

    /// Tag-dispatched variant-field read by value. `data_relative_offsets[tag]`
    /// is the field's data-region-relative offset in that variant, or `None`
    /// when the variant lacks the field (reading it aborts). Offsets are shifted
    /// by `ENUM_DATA_OFFSET` to full object-relative offsets, matching
    /// [`MicroOp::enum_borrow_variant_field_by_tag`].
    pub fn enum_read_variant_field_by_tag(
        enum_ref: FrameOffset,
        data_relative_offsets: &[Option<u32>],
        dst: FrameOffset,
        size: u32,
    ) -> Self {
        MicroOp::EnumReadVariantFieldByTag {
            dst,
            enum_ref,
            offsets: Self::to_object_relative_offsets(data_relative_offsets),
            size,
        }
    }

    /// Tag-dispatched variant-field write by value; offset handling mirrors
    /// [`MicroOp::enum_read_variant_field_by_tag`].
    pub fn enum_write_variant_field_by_tag(
        enum_ref: FrameOffset,
        data_relative_offsets: &[Option<u32>],
        src: FrameOffset,
        size: u32,
    ) -> Self {
        MicroOp::EnumWriteVariantFieldByTag {
            enum_ref,
            offsets: Self::to_object_relative_offsets(data_relative_offsets),
            src,
            size,
        }
    }

    /// Deep-copy the owned heap pointers that `pointers` locates within the
    /// value at `base`, making a freshly byte-copied value independent. Uses
    /// [`OwnedPointers::OneSlot`] when `pointers` is a single slot.
    pub fn deep_copy_heap_ptrs(base: FrameOffset, pointers: PointerMap) -> Self {
        MicroOp::DeepCopyHeapPtrs {
            base,
            pointers: OwnedPointers::from_map(pointers),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn micro_op_size() {
        // TODO(perf):
        //   Size is dominated by indirect call: refactor to keep variant size
        //   small and keep call metadata in a side table.
        assert_eq!(std::mem::size_of::<MicroOp>(), 48);
    }
}
