// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! For every micro-op, the frame slots it touches and how the interpreter
//! accesses each one. The well-formedness checker checks accesses against this
//! table; any other tool that needs it should use it rather than re-derive it
//! from the interpreter.

use super::{
    CallClosureOp, FrameOffset, IntBinaryOp, IntCastOp, IntCmpOp, IntNegateOp, IntShiftOp,
    IntWidth, JumpIntCmpOp, JumpValueCmpOp, JumpValueRefCmpOp, MicroOp, OwnedPointers,
    PackClosureOp, ShiftOperand, ValueCmpOp, ValueRefCmpOp, VecPackOp, VecUnpackOp,
};
use crate::{
    pointer_map::MapEntry,
    prepared_module::ConstantPoolProvider,
    types::{int_slot_size_and_align, InternedType, ADDRESS_SLOT, PTR_SLOT, REF_SLOT},
    value_layout::{LayoutId, LayoutKind, LayoutProvider},
};
use move_binary_format::file_format::ConstantPoolIndex;
use std::ops::Range;

/// The op's logical access to a frame slot. A read/write slot is reported only
/// once.
pub enum FrameOperandAccess {
    Read,
    Write,
    ReadWrite,
}

impl FrameOperandAccess {
    pub fn writes(self) -> bool {
        matches!(self, Self::Write | Self::ReadWrite)
    }
}

/// How the interpreter accesses a frame slot.
#[derive(Clone, Copy)]
pub enum OperandKind {
    /// A 1-byte `0`/`1` boolean.
    Bool,
    /// An integer of the given width, signed or unsigned, at its natural
    /// alignment capped at `MAX_ALIGN`.
    Int(IntWidth),
    /// An aligned 8-byte heap pointer.
    Ptr,
    /// An inline struct whose layout identifies its heap pointers. The operand
    /// spans the whole struct and requires pointer alignment.
    NestedPtrs(LayoutId),
    /// An aligned 16-byte reference `(base, byte_offset)`.
    FatPtr,
    /// An inline `address` or `signer`.
    Address,
    /// `n` bytes moved with a byte copy or an explicitly unaligned load/store.
    Bytes(u32),
    /// A by-value comparison operand: occupies the type's in-frame size and
    /// alignment, which only a layout provider can resolve.
    Value(InternedType),
    /// The in-frame image of a constant-pool entry, sized and aligned for
    /// the constant's type, which only the constant pool can resolve.
    Constant(ConstantPoolIndex),
}

/// Why [`OperandKind::width_and_align`] could not determine an operand's
/// width and alignment.
pub enum OperandLayoutError {
    /// A `Value(ty)` whose type has no layout.
    NoLayout(InternedType),
    /// A `NestedPtrs(id)` whose layout id is unknown.
    UnknownLayout(LayoutId),
    /// A `Constant(idx)` that is not in the constant pool.
    NoConstant(ConstantPoolIndex),
    /// A `Constant(idx)` whose type has no layout.
    ConstantHasNoLayout(ConstantPoolIndex),
}

impl OperandKind {
    /// `(width, align)` of the interpreter's access to this operand. Fixed by
    /// the slot convention for every kind except `NestedPtrs` and `Value`, which
    /// look up a layout, and `Constant`, which looks up the constant's type and
    /// then its layout.
    pub fn width_and_align(
        self,
        layouts: &(impl LayoutProvider + ?Sized),
        constants: &(impl ConstantPoolProvider + ?Sized),
    ) -> Result<(u32, u32), OperandLayoutError> {
        use OperandKind::*;
        Ok(match self {
            Bool => int_slot_size_and_align(1),
            Int(w) => int_slot_size_and_align(w.num_bytes()),
            Ptr => PTR_SLOT,
            NestedPtrs(id) => layouts
                .layout(id)
                .map(|layout| (layout.size, PTR_SLOT.1))
                .ok_or(OperandLayoutError::UnknownLayout(id))?,
            FatPtr => REF_SLOT,
            Address => ADDRESS_SLOT,
            Bytes(n) => (n, 1),
            Value(ty) => layouts
                .layout_by_ty(ty)
                .map(|layout| (layout.size, layout.align))
                .ok_or(OperandLayoutError::NoLayout(ty))?,
            Constant(idx) => {
                let ty = constants
                    .constant_type(idx)
                    .ok_or(OperandLayoutError::NoConstant(idx))?;
                layouts
                    .layout_by_ty(ty)
                    .map(|layout| (layout.size, layout.align))
                    .ok_or(OperandLayoutError::ConstantHasNoLayout(idx))?
            },
        })
    }

    /// Bytes known to hold non-pointer data, relative to the operand's start.
    /// Uses only fixed representations and published layout flags, without
    /// walking aggregate fields. Raw byte copies can carry pointers.
    pub fn non_pointer_range(
        self,
        layouts: &(impl LayoutProvider + ?Sized),
        constants: &(impl ConstantPoolProvider + ?Sized),
    ) -> Option<Range<u32>> {
        use OperandKind::*;
        let layout = match self {
            Bool => return Some(0..1),
            Int(w) => return Some(0..w.num_bytes()),
            Address => return Some(0..ADDRESS_SLOT.0),
            FatPtr => return Some(PTR_SLOT.0..REF_SLOT.0),
            Ptr | NestedPtrs(_) | Bytes(_) => return None,
            Value(ty) => layouts.layout_by_ty(ty)?,
            Constant(idx) => layouts.layout_by_ty(constants.constant_type(idx)?)?,
        };
        if layout.has_no_pointers_no_padding() {
            Some(0..layout.size)
        } else if matches!(layout.kind, LayoutKind::Ref) {
            Some(PTR_SLOT.0..REF_SLOT.0)
        } else {
            None
        }
    }
}

/// Declares the frame operands of each `MicroOp` variant and expands to an
/// exhaustive `match` that reports them to `$f`. A struct-field variant lists
/// every field: first the ones its `slot => (kind, access)` pairs use, then,
/// after a `;`, the ones that are not frame slots. A field in neither list is
/// a compile error. Payload variants delegate to the payload's own
/// `for_each_frame_operand`.
macro_rules! for_each_frame_operand {
    (
        $op:expr, $f:ident;
        fields: { $( $Variant:ident { $($bind:ident),* $(; $($skip:ident),*)? } => [ $( $slot:expr => ($kind:expr, $access:expr) ),* ] ),* $(,)? }
        payloads: { $( $PVariant:ident ),* $(,)? }
    ) => {
        match *$op {
            $( MicroOp::$Variant { $($bind,)* $($($skip: _,)*)? } => { $( $f($slot, $kind, $access); )* } )*
            $( MicroOp::$PVariant(ref op) => op.for_each_frame_operand($f), )*
        }
    };
}

impl MicroOp {
    /// Reports every frame slot this op reads or writes, with the kind of
    /// access. `DeepCopyHeapPtrs` reports `base + off` saturated, so an
    /// overflowing offset still surfaces as an out-of-frame slot. Calls have
    /// implicit frame effects checked through their ABI; heap effects and GC
    /// relocation are not additional logical frame destinations.
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        use FrameOperandAccess::*;
        use IntWidth::{W64, W8};
        use OperandKind::*;
        for_each_frame_operand! {
            self, f;
            fields: {
                // Data movement: immediates are byte arrays; `Move8` is unaligned.
                StoreImm1 { dst; imm } => [dst => (Bytes(1), Write)],
                StoreImm2 { dst; imm } => [dst => (Bytes(2), Write)],
                StoreImm4 { dst; imm } => [dst => (Bytes(4), Write)],
                StoreImm8 { dst; imm } => [dst => (Bytes(8), Write)],
                StoreImm16 { dst; imm } => [dst => (Bytes(16), Write)],
                StoreImm32 { dst; imm } => [dst => (Bytes(32), Write)],
                Move8 { dst, src } => [src => (Bytes(8), Read), dst => (Bytes(8), Write)],
                Move { dst, src, size } => [src => (Bytes(size), Read), dst => (Bytes(size), Write)],
                StoreRandomU64 { dst } => [dst => (Int(W64), Write)],
                // u64 arithmetic.
                AddU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                SubU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                MulU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                DivU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                ModU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                BitAndU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                BitOrU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                BitXorU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read), dst => (Int(W64), Write)],
                ShlU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W8), Read), dst => (Int(W64), Write)],
                ShrU64 { dst, lhs, rhs } => [lhs => (Int(W64), Read), rhs => (Int(W8), Read), dst => (Int(W64), Write)],
                AddU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                SubU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                RSubU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                MulU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                DivU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                ModU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                ShlU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                ShrU64Imm { dst, src; imm } => [src => (Int(W64), Read), dst => (Int(W64), Write)],
                // Booleans.
                BoolNot { dst, src } => [src => (Bool, Read), dst => (Bool, Write)],
                BoolAnd { dst, lhs, rhs } => [lhs => (Bool, Read), rhs => (Bool, Read), dst => (Bool, Write)],
                BoolOr { dst, lhs, rhs } => [lhs => (Bool, Read), rhs => (Bool, Read), dst => (Bool, Write)],
                // Control flow.
                CallByName { ; module_id, func_name, ty_args } => [],
                CallByNameExempt { ; module_id, func_name, ty_args } => [],
                CallByPtr { ; ptr } => [],
                CallByPtrExempt { ; ptr } => [],
                CallNative { ; native_idx, ty_args, abi } => [],
                Return {} => [],
                Jump { ; target, gas } => [],
                JumpNotZeroU64 { src; target, gas_taken, gas_fallthrough } => [src => (Int(W64), Read)],
                JumpNotZeroByte { src; target, gas_taken, gas_fallthrough } => [src => (Int(W8), Read)],
                JumpZeroByte { src; target, gas_taken, gas_fallthrough } => [src => (Int(W8), Read)],
                JumpGreaterEqualU64Imm { src; target, imm, gas_taken, gas_fallthrough } => [src => (Int(W64), Read)],
                JumpLessU64Imm { src; target, imm, gas_taken, gas_fallthrough } => [src => (Int(W64), Read)],
                JumpGreaterU64Imm { src; target, imm, gas_taken, gas_fallthrough } => [src => (Int(W64), Read)],
                JumpLessEqualU64Imm { src; target, imm, gas_taken, gas_fallthrough } => [src => (Int(W64), Read)],
                JumpLessU64 { lhs, rhs; target, gas_taken, gas_fallthrough } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read)],
                JumpGreaterEqualU64 { lhs, rhs; target, gas_taken, gas_fallthrough } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read)],
                JumpNotEqualU64 { lhs, rhs; target, gas_taken, gas_fallthrough } => [lhs => (Int(W64), Read), rhs => (Int(W64), Read)],
                Abort { code } => [code => (Int(W64), Read)],
                // `message` is an owned `vector<u8>` heap pointer, read by value.
                AbortMsg { code, message } => [code => (Int(W64), Read), message => (Ptr, Read)],
                // Vectors: `vec_ref` is a reference to the vector slot.
                VecNew { dst } => [dst => (Ptr, Write)],
                VecLen { dst, vec_ref } => [vec_ref => (FatPtr, Read), dst => (Int(W64), Write)],
                VecPushBack { vec_ref, elem, elem_size; descriptor_id } => [vec_ref => (FatPtr, Read), elem => (Bytes(elem_size), Read)],
                VecPopBack { dst, vec_ref, elem_size } => [vec_ref => (FatPtr, Read), dst => (Bytes(elem_size), Write)],
                VecLoadElem { dst, vec_ref, idx, elem_size } => [vec_ref => (FatPtr, Read), idx => (Int(W64), Read), dst => (Bytes(elem_size), Write)],
                VecStoreElem { vec_ref, idx, src, elem_size } => [vec_ref => (FatPtr, Read), idx => (Int(W64), Read), src => (Bytes(elem_size), Read)],
                VecSwap { vec_ref, idx_a, idx_b; elem_size } => [vec_ref => (FatPtr, Read), idx_a => (Int(W64), Read), idx_b => (Int(W64), Read)],
                VecBorrow { dst, vec_ref, idx; elem_size } => [vec_ref => (FatPtr, Read), idx => (Int(W64), Read), dst => (FatPtr, Write)],
                StoreImmVec { dst, idx } => [dst => (Constant(idx), Write)],
                // References. `SlotBorrow.local` is only addressed, never read.
                SlotBorrow { dst; local } => [dst => (FatPtr, Write)],
                HeapBorrow { dst, obj_ref; offset } => [obj_ref => (FatPtr, Read), dst => (FatPtr, Write)],
                ReadRef { dst, ref_ptr, size } => [ref_ptr => (FatPtr, Read), dst => (Bytes(size), Write)],
                WriteRef { ref_ptr, src, size } => [ref_ptr => (FatPtr, Read), src => (Bytes(size), Read)],
                HeapReadOffset { dst, obj_ref, size; offset } => [obj_ref => (FatPtr, Read), dst => (Bytes(size), Write)],
                HeapWriteOffset { obj_ref, src, size; offset } => [obj_ref => (FatPtr, Read), src => (Bytes(size), Read)],
                DeriveRefOffsetImm { dst_ref, src_ref; offset } => [src_ref => (FatPtr, Read), dst_ref => (FatPtr, Write)],
                ReadRefOffset { dst, ref_ptr, size; offset } => [ref_ptr => (FatPtr, Read), dst => (Bytes(size), Write)],
                WriteRefOffset { ref_ptr, src, size; offset } => [ref_ptr => (FatPtr, Read), src => (Bytes(size), Read)],
                // Heap objects: the pointer slot is aligned; the 8-byte field
                // moves access the frame side unaligned.
                HeapNew { dst; descriptor_id } => [dst => (Ptr, Write)],
                HeapMoveFrom8 { dst, heap_ptr; offset } => [heap_ptr => (Ptr, Read), dst => (Bytes(8), Write)],
                HeapMoveTo8 { heap_ptr, src; offset } => [heap_ptr => (Ptr, Read), src => (Bytes(8), Read)],
                HeapMoveToImm8 { heap_ptr; offset, imm } => [heap_ptr => (Ptr, Read)],
                HeapMoveFrom { dst, heap_ptr, size; offset } => [heap_ptr => (Ptr, Read), dst => (Bytes(size), Write)],
                HeapMoveTo { heap_ptr, src, size; offset } => [heap_ptr => (Ptr, Read), src => (Bytes(size), Read)],
                // Global storage: `addr` is an inline address.
                Exists { dst, addr; ty } => [addr => (Address, Read), dst => (Bool, Write)],
                BorrowGlobal { dst, addr; ty } => [addr => (Address, Read), dst => (FatPtr, Write)],
                BorrowGlobalMut { dst, addr; ty } => [addr => (Address, Read), dst => (FatPtr, Write)],
                MoveFrom { dst, addr; ty } => [addr => (Address, Read), dst => (Ptr, Write)],
                MoveTo { signer_ref, src; ty } => [signer_ref => (FatPtr, Read), src => (Ptr, Read)],
                // Debugging.
                ForceGC {} => [],
                // Enums.
                EnumTestTag { dst, enum_ref; variant } => [enum_ref => (FatPtr, Read), dst => (Bool, Write)],
                EnumBorrowVariantFieldByTag { dst, enum_ref; offsets } => [enum_ref => (FatPtr, Read), dst => (FatPtr, Write)],
                EnumCheckVariant { enum_ptr; variant } => [enum_ptr => (Ptr, Read)],
                EnumNew { dst; descriptor_id, variant } => [dst => (Ptr, Write)],
                EnumReadVariantFieldByTag { dst, enum_ref, size; offsets } => [enum_ref => (FatPtr, Read), dst => (Bytes(size), Write)],
                EnumWriteVariantFieldByTag { enum_ref, src, size; offsets } => [enum_ref => (FatPtr, Read), src => (Bytes(size), Read)],
                // `pointers` determines the number of operands, so report them below.
                DeepCopyHeapPtrs { ; base, pointers } => [],
            }
            payloads: {
                IntAdd, IntSub, IntMul, IntDiv, IntMod, IntBitAnd, IntBitOr, IntBitXor,
                IntShl, IntShr, IntNegate, IntCast,
                IntCmp, ValueCmp, ValueRefCmp,
                JumpIntCmp, JumpValueCmp, JumpValueRefCmp,
                VecPack, VecUnpack, PackClosure, CallClosure,
            }
        }
        // Each direct slot or nested struct contributes one read/write operand
        // at `base + offset`.
        if let MicroOp::DeepCopyHeapPtrs { base, ref pointers } = *self {
            let mut report =
                |off: u32, kind| f(FrameOffset(base.0.saturating_add(off)), kind, ReadWrite);
            match pointers {
                OwnedPointers::OneSlot(off) => report(*off, Ptr),
                OwnedPointers::Map(map) => {
                    for entry in map.entries() {
                        match entry {
                            MapEntry::Slot(off) => report(off, Ptr),
                            MapEntry::Nested(value) => {
                                report(value.offset, NestedPtrs(value.layout))
                            },
                        }
                    }
                },
            }
        }
    }
}

impl IntBinaryOp {
    /// `lhs`, `dst`, and a slot `rhs` are all `rhs.byte_width()` wide.
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self { dst, lhs, ref rhs } = self;
        let w = rhs.width();
        f(lhs, OperandKind::Int(w), FrameOperandAccess::Read);
        if let Some(rhs) = rhs.slot_offset() {
            f(rhs, OperandKind::Int(w), FrameOperandAccess::Read);
        }
        f(dst, OperandKind::Int(w), FrameOperandAccess::Write);
    }
}

impl IntShiftOp {
    /// `lhs` and `dst` are `ty.byte_width()` wide; a slot `rhs` is one byte.
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self { ty, dst, lhs, rhs } = self;
        let w = ty.width();
        f(lhs, OperandKind::Int(w), FrameOperandAccess::Read);
        if let ShiftOperand::SlotU8(rhs) = rhs {
            f(
                rhs,
                OperandKind::Int(IntWidth::W8),
                FrameOperandAccess::Read,
            );
        }
        f(dst, OperandKind::Int(w), FrameOperandAccess::Write);
    }
}

impl IntNegateOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self { ty, dst, src } = self;
        let w = ty.width();
        f(src, OperandKind::Int(w), FrameOperandAccess::Read);
        f(dst, OperandKind::Int(w), FrameOperandAccess::Write);
    }
}

impl IntCastOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self { from, to, dst, src } = self;
        f(
            src,
            OperandKind::Int(from.width()),
            FrameOperandAccess::Read,
        );
        f(dst, OperandKind::Int(to.width()), FrameOperandAccess::Write);
    }
}

impl IntCmpOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            op: _,
            dst,
            lhs,
            ref rhs,
        } = self;
        let w = rhs.width();
        f(lhs, OperandKind::Int(w), FrameOperandAccess::Read);
        if let Some(rhs) = rhs.slot_offset() {
            f(rhs, OperandKind::Int(w), FrameOperandAccess::Read);
        }
        f(dst, OperandKind::Bool, FrameOperandAccess::Write);
    }
}

impl JumpIntCmpOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            target: _,
            op: _,
            lhs,
            ref rhs,
            gas_taken: _,
            gas_fallthrough: _,
        } = self;
        let w = rhs.width();
        f(lhs, OperandKind::Int(w), FrameOperandAccess::Read);
        if let Some(rhs) = rhs.slot_offset() {
            f(rhs, OperandKind::Int(w), FrameOperandAccess::Read);
        }
    }
}

impl ValueCmpOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            negate: _,
            dst,
            lhs,
            rhs,
            ty,
        } = self;
        f(lhs, OperandKind::Value(ty), FrameOperandAccess::Read);
        f(rhs, OperandKind::Value(ty), FrameOperandAccess::Read);
        f(dst, OperandKind::Bool, FrameOperandAccess::Write);
    }
}

impl ValueRefCmpOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            negate: _,
            dst,
            lhs,
            rhs,
            ty: _,
        } = self;
        f(lhs, OperandKind::FatPtr, FrameOperandAccess::Read);
        f(rhs, OperandKind::FatPtr, FrameOperandAccess::Read);
        f(dst, OperandKind::Bool, FrameOperandAccess::Write);
    }
}

impl JumpValueCmpOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            target: _,
            negate: _,
            lhs,
            rhs,
            ty,
            gas_taken: _,
            gas_fallthrough: _,
        } = self;
        f(lhs, OperandKind::Value(ty), FrameOperandAccess::Read);
        f(rhs, OperandKind::Value(ty), FrameOperandAccess::Read);
    }
}

impl JumpValueRefCmpOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            target: _,
            negate: _,
            lhs,
            rhs,
            ty: _,
            gas_taken: _,
            gas_fallthrough: _,
        } = self;
        f(lhs, OperandKind::FatPtr, FrameOperandAccess::Read);
        f(rhs, OperandKind::FatPtr, FrameOperandAccess::Read);
    }
}

impl VecPackOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            dst,
            descriptor_id: _,
            elem_size,
            ref srcs,
        } = self;
        for &src in srcs {
            f(src, OperandKind::Bytes(elem_size), FrameOperandAccess::Read);
        }
        f(dst, OperandKind::Ptr, FrameOperandAccess::Write);
    }
}

impl VecUnpackOp {
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            src,
            elem_size,
            ref dsts,
        } = self;
        f(src, OperandKind::Ptr, FrameOperandAccess::Read);
        for &dst in dsts {
            f(
                dst,
                OperandKind::Bytes(elem_size),
                FrameOperandAccess::Write,
            );
        }
    }
}

impl PackClosureOp {
    /// Captured values are byte-copied into the captured-data object.
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            dst,
            func_ref: _,
            mask: _,
            persistent: _,
            captured_data_descriptor_id: _,
            values_size: _,
            captured_layout_id: _,
            ref captured,
        } = self;
        for slot in captured {
            f(
                slot.offset,
                OperandKind::Bytes(slot.size),
                FrameOperandAccess::Read,
            );
        }
        f(dst, OperandKind::Ptr, FrameOperandAccess::Write);
    }
}

impl CallClosureOp {
    /// Provided arguments are byte-copied into the callee frame.
    pub fn for_each_frame_operand(
        &self,
        f: &mut dyn FnMut(FrameOffset, OperandKind, FrameOperandAccess),
    ) {
        let &Self {
            closure_src,
            closure_ty: _,
            ref provided_args,
        } = self;
        f(closure_src, OperandKind::Ptr, FrameOperandAccess::Read);
        for slot in provided_args {
            f(
                slot.offset,
                OperandKind::Bytes(slot.size),
                FrameOperandAccess::Read,
            );
        }
    }
}
