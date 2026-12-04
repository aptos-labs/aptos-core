// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Static verifier for `Function` bodies. Checks well-formedness properties
//! that would otherwise cause undefined behavior at runtime: frame bounds,
//! pointer slot validity, invalid jump targets, op/descriptor variant
//! mismatch, etc.
//!
//! The loader runs [`verify_function`] on every lowered function before it
//! is cached, so a rejected lowering never reaches the interpreter. The test
//! harnesses that build `Function`s by hand call [`assert_verified`] instead.
//!
//! Descriptor checks use the kind and size required by the instruction.
//! [`PointerMap::check`] validates map entries against their region and resolves
//! nested struct layouts. [`crate::ObjectDescriptor`] constructors enforce
//! descriptor-specific size and map bounds at publication.
//!
//! TODO(cleanup):
//! 1. Call this something other than verifier (well-formedness checker) to
//!    avoid ambiguity with bytecode verifier.
//! 2. Replace various hard-coded constants with named constants.
//! 3. Precisely list out what is checked and what is out of scope.
//! 4. For instructions with more than 1 destination, they must be disjoint.

use crate::{
    captured_values_size,
    native::{FrameSlot, NativeABI},
    next_captured_value_offset,
    types::{view_type_list, InternedType},
    CallClosureOp, ClosureFuncRef, CodeOffset, DescriptorId, DescriptorProvider, FrameOffset,
    Function, IntBinaryOp, LayoutId, LayoutKind, LayoutProvider, MapEntry, MicroOp,
    ObjectDescriptorInner, OwnedPointers, PackClosureOp, PointerMap, ShiftOperand,
    CLOSURE_DESCRIPTOR_ID, ENUM_DATA_OFFSET, FRAME_METADATA_SIZE,
};
use shared_dsa::UnorderedSet;
use std::fmt;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct VerificationError {
    pub func_name: String,
    pub pc: Option<usize>,
    pub message: String,
}

impl fmt::Display for VerificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pc {
            Some(pc) => write!(f, "'{}', pc {}: {}", self.func_name, pc, self.message),
            None => write!(f, "'{}': {}", self.func_name, self.message),
        }
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Validate a single function and its pointer slots against the descriptor
/// provider. Returns an empty `Vec` on success.
pub fn verify_function<P: DescriptorProvider + LayoutProvider + ?Sized>(
    func: &Function,
    provider: &P,
) -> Vec<VerificationError> {
    let mut errors = Vec::new();
    let mut fv = FunctionVerifier {
        func,
        provider,
        errors: &mut errors,
        checked_maps: UnorderedSet::new(),
        checked_layouts: UnorderedSet::new(),
        frame_ranges: Vec::new(),
        ranges: Vec::new(),
    };
    fv.verify();
    errors
}

/// Validate every function in a program against a shared descriptor
/// provider. Errors from each function are concatenated.
pub fn verify_program<P: DescriptorProvider + LayoutProvider + ?Sized>(
    funcs: &[&Function],
    provider: &P,
) -> Vec<VerificationError> {
    let mut errors = Vec::new();
    for func in funcs {
        errors.extend(verify_function(func, provider));
    }
    errors
}

// ---------------------------------------------------------------------------
// Per-function verifier — holds shared state so helpers don't need many args
// ---------------------------------------------------------------------------

struct FunctionVerifier<'a, P: DescriptorProvider + LayoutProvider + ?Sized> {
    func: &'a Function,
    provider: &'a P,
    errors: &'a mut Vec<VerificationError>,
    /// Descriptor maps already checked for a given region size in this function.
    /// Captured-data objects can share a descriptor across sizes. Only membership
    /// matters, and the keys come from the lowered function's descriptors and
    /// region sizes.
    checked_maps: UnorderedSet<(DescriptorId, u32)>,
    /// Struct layouts whose maps and reachable struct layouts passed
    /// [`PointerMap::check`]. Only membership matters. The default hasher uses
    /// table-assigned layout IDs.
    checked_layouts: UnorderedSet<LayoutId>,
    /// Frame-map ranges retained for overlap checks at every safe point.
    frame_ranges: Vec<(usize, usize)>,
    /// Scratch space for the current frame, safe-point, or native argument map.
    ranges: Vec<(usize, usize)>,
}

impl<P: DescriptorProvider + LayoutProvider + ?Sized> FunctionVerifier<'_, P> {
    fn verify(&mut self) {
        let code = self.func.code.ops();

        let base_map = &self.func.frame_layout.pointers;
        let safe_point_layouts = self.func.safe_point_layouts.entries();

        // --- Function-level sanity ---
        // Code must be non-empty (at minimum a Return).
        if code.is_empty() {
            self.err(None, "code must be non-empty");
        }

        // --- Frame geometry ---
        // extended_frame_size must be large enough to hold locals + metadata.
        if self.func.frame_size() > self.func.extended_frame_size {
            self.err(
                None,
                format!(
                    "extended_frame_size ({}) must be >= frame_size() (param_and_local_sizes_sum {} + FRAME_METADATA_SIZE {} = {})",
                    self.func.extended_frame_size,
                    self.func.param_and_local_sizes_sum,
                    FRAME_METADATA_SIZE,
                    self.func.frame_size()
                ),
            );
        }
        // There is one return slot per return type, and every slot stays within
        // the frame's data region.
        let num_return_tys = view_type_list(self.func.return_tys).len();
        if self.func.return_slots.len() != num_return_tys {
            self.err(
                None,
                format!(
                    "number of return slots ({}) must equal number of return types ({})",
                    self.func.return_slots.len(),
                    num_return_tys
                ),
            );
        }
        for slot in &self.func.return_slots {
            // Two `u32`s widened to `usize` cannot overflow on a 64-bit target.
            let end = slot.offset.0 as usize + slot.size as usize;
            if end > self.func.param_and_local_sizes_sum {
                self.err(
                    None,
                    format!(
                        "return slot [{}, {}) exceeds param_and_local_sizes_sum ({})",
                        slot.offset.0, end, self.func.param_and_local_sizes_sum
                    ),
                );
            }
        }
        // param_region_size must fit within the data region.
        if self.func.param_region_size > self.func.param_and_local_sizes_sum {
            self.err(
                None,
                format!(
                    "param_region_size ({}) must be <= param_and_local_sizes_sum ({})",
                    self.func.param_region_size, self.func.param_and_local_sizes_sum
                ),
            );
        }
        // Frame zeroing starts at `param_region_size`. If it starts past the last
        // parameter, the caller and the zeroing step both leave the gap
        // uninitialized.
        let params_end = self
            .func
            .param_slots
            .iter()
            .map(|slot| slot.offset.0 as usize + slot.size as usize)
            .max()
            .unwrap_or(0);
        if self.func.param_region_size != params_end {
            self.err(
                None,
                format!(
                    "param_region_size ({}) must equal the end of the parameter slots ({})",
                    self.func.param_region_size, params_end
                ),
            );
        }
        // param_and_local_sizes_sum must be 8-byte aligned. The runtime writes
        // frame metadata (saved pc/fp/func_ptr) at `fp + param_and_local_sizes_sum`
        // via `write_u64`, which requires 8-byte alignment, and the callee
        // frame pointer (`fp + param_and_local_sizes_sum + FRAME_METADATA_SIZE`)
        // inherits this alignment for the callee's slot accesses.
        if !self.func.param_and_local_sizes_sum.is_multiple_of(8) {
            self.err(
                None,
                format!(
                    "param_and_local_sizes_sum ({}) must be 8-byte aligned",
                    self.func.param_and_local_sizes_sum
                ),
            );
        }

        // Origins: bytecode provenance of each micro-op.
        // Either absent (hand-built functions with no bytecode ancestry) or
        // one entry per micro-op; a partial table would attribute errors to
        // wrong bytecode offsets.
        let origins = self.func.code.origins();
        if !origins.is_empty() && origins.len() != code.len() {
            self.err(
                None,
                format!(
                    "number of origins ({}) must be zero or equal number of micro-ops ({})",
                    origins.len(),
                    code.len()
                ),
            );
        }

        // --- Base frame_layout: pointer slots valid at every PC ---
        self.check_frame_map(None, "frame_layout", base_map);
        // Keep the frame map's ranges for the safe-point overlap checks below.
        std::mem::swap(&mut self.frame_ranges, &mut self.ranges);
        // A base-map entry beyond the parameters is live from frame creation.
        // Zeroing prevents GC from reading a stale pointer before the slot is
        // written.
        if !self.func.zero_frame && base_map.end() as usize > self.func.param_region_size {
            self.err(
                None,
                format!(
                    "frame_layout traces bytes up to {} past the parameters ending at {}, \
                     but zero_frame is false",
                    base_map.end(),
                    self.func.param_region_size
                ),
            );
        }

        // --- Safe-point layouts: per-PC pointer slots ---

        // Entries must be strictly sorted by code_offset.
        for w in safe_point_layouts.windows(2) {
            if w[0].code_offset.0 >= w[1].code_offset.0 {
                self.err(
                    None,
                    format!(
                        "safe_point_layouts: entries not strictly sorted (code_offset {} >= {})",
                        w[0].code_offset.0, w[1].code_offset.0
                    ),
                );
                break;
            }
        }

        // Per-entry: valid code_offset, op-kind matches top-frame-only
        // contract, a valid map within the frame, disjoint from
        // frame_layout.
        for entry in safe_point_layouts {
            let co = entry.code_offset.0;

            if (co as usize) >= code.len() {
                self.err(
                    None,
                    format!(
                        "safe_point_layouts: code_offset {} out of bounds (code length {})",
                        co,
                        code.len()
                    ),
                );
            } else {
                // Top-frame-only contract: an entry must sit at the
                // PC of an allocating op (see `MicroOp::is_allocating`).
                let op = &code[co as usize];
                if !op.is_allocating() {
                    self.err(
                        Some(co as usize),
                        format!(
                            "safe_point_layouts: code_offset {} is not at an allocating op; \
                             top-frame-only contract — see `SafePointEntry`",
                            co
                        ),
                    );
                }
            }

            let sp_map = &entry.layout.pointers;
            self.check_frame_map(Some(co as usize), "safe_point_layouts", sp_map);
            if let Some((sp_range, base_range)) = first_overlap(&self.ranges, &self.frame_ranges) {
                self.err(
                    Some(co as usize),
                    format!(
                        "safe_point_layouts: traced [{}, {}) overlaps frame_layout [{}, {})",
                        sp_range.0, sp_range.1, base_range.0, base_range.1
                    ),
                );
            }
        }

        // --- Per-instruction checks ---
        // Frame access bounds, jump targets, descriptor validity, etc.
        for (pc, instr) in code.iter().enumerate() {
            self.verify_instruction(pc, instr);
        }
    }

    fn verify_instruction(&mut self, pc: usize, instr: &MicroOp) {
        match *instr {
            MicroOp::StoreImm1 { dst, imm: _ } => {
                self.check_frame_access_1(pc, dst);
            },

            MicroOp::StoreImm2 { dst, imm: _ } => {
                self.check_frame_access(Some(pc), dst, 2);
            },

            MicroOp::StoreImm4 { dst, imm: _ } => {
                self.check_frame_access(Some(pc), dst, 4);
            },

            MicroOp::StoreImm8 { dst, imm: _ } => {
                self.check_frame_access_8(pc, dst);
            },

            MicroOp::StoreImm16 { dst, imm: _ } => {
                self.check_frame_access(Some(pc), dst, 16);
            },

            MicroOp::StoreImm32 { dst, imm: _ } => {
                self.check_frame_access(Some(pc), dst, 32);
            },

            MicroOp::StoreRandomU64 { dst } => {
                self.check_frame_access_8(pc, dst);
            },

            MicroOp::AddU64Imm { dst, src, imm: _ }
            | MicroOp::SubU64Imm { dst, src, imm: _ }
            | MicroOp::RSubU64Imm { dst, src, imm: _ }
            | MicroOp::MulU64Imm { dst, src, imm: _ } => {
                self.check_frame_access_8(pc, src);
                self.check_frame_access_8(pc, dst);
            },

            // These unchecked u64 ops require `imm != 0`. Lowering uses checked
            // ops for zero divisors, so an invalid immediate here is a lowering bug.
            MicroOp::DivU64Imm { dst, src, imm } | MicroOp::ModU64Imm { dst, src, imm } => {
                self.check_frame_access_8(pc, src);
                self.check_frame_access_8(pc, dst);
                if imm == 0 {
                    self.err(Some(pc), "division by zero (imm)");
                }
            },

            // These unchecked u64 ops require `imm < 64`. Lowering uses checked
            // ops for out-of-range shifts, so an invalid immediate here is a lowering bug.
            MicroOp::ShlU64Imm { dst, src, imm } | MicroOp::ShrU64Imm { dst, src, imm } => {
                self.check_frame_access_8(pc, src);
                self.check_frame_access_8(pc, dst);
                if imm >= 64 {
                    self.err(Some(pc), format!("shift amount {} exceeds 63 (imm)", imm));
                }
            },

            MicroOp::Move8 { dst, src } => {
                self.check_frame_access_8(pc, src);
                self.check_frame_access_8(pc, dst);
            },

            MicroOp::AddU64 { dst, lhs, rhs }
            | MicroOp::SubU64 { dst, lhs, rhs }
            | MicroOp::MulU64 { dst, lhs, rhs }
            | MicroOp::DivU64 { dst, lhs, rhs }
            | MicroOp::ModU64 { dst, lhs, rhs }
            | MicroOp::BitAndU64 { dst, lhs, rhs }
            | MicroOp::BitOrU64 { dst, lhs, rhs }
            | MicroOp::BitXorU64 { dst, lhs, rhs } => {
                self.check_frame_access_8(pc, lhs);
                self.check_frame_access_8(pc, rhs);
                self.check_frame_access_8(pc, dst);
            },

            // Shifts: `rhs` is a 1-byte slot (the Move shift amount is u8).
            MicroOp::ShlU64 { dst, lhs, rhs } | MicroOp::ShrU64 { dst, lhs, rhs } => {
                self.check_frame_access_8(pc, lhs);
                self.check_frame_access_1(pc, rhs);
                self.check_frame_access_8(pc, dst);
            },

            // Unspecialized integer binary ops. Checks:
            //   - `dst`, `lhs`, and (if `rhs` is a slot) `rhs` are all
            //     in-bounds slots of width `op.rhs.byte_width()`.
            //   - Bitwise ops reject signed operands.
            // Zero immediate divisors are valid here: `IntDiv` and `IntMod`
            // report division by zero only when executed.
            MicroOp::IntAdd(ref op)
            | MicroOp::IntSub(ref op)
            | MicroOp::IntMul(ref op)
            | MicroOp::IntDiv(ref op)
            | MicroOp::IntMod(ref op) => {
                self.check_int_binop_frame_access(pc, op);
            },
            MicroOp::IntBitAnd(ref op) | MicroOp::IntBitOr(ref op) | MicroOp::IntBitXor(ref op) => {
                self.check_int_binop_frame_access(pc, op);
                if op.rhs.is_signed() {
                    self.err(Some(pc), "bitwise on signed type");
                }
            },

            // `lhs` and `dst` use `op.ty.byte_width()` bytes; `rhs` is a
            // one-byte slot or an inline u8. Shift amounts and signedness are
            // checked at runtime, so out-of-range immediates are valid here.
            MicroOp::IntShl(op) | MicroOp::IntShr(op) => {
                let size = op.ty.byte_width() as u32;
                self.check_frame_access(Some(pc), op.lhs, size);
                self.check_frame_access(Some(pc), op.dst, size);
                match op.rhs {
                    ShiftOperand::SlotU8(rhs) => self.check_frame_access_1(pc, rhs),
                    ShiftOperand::ImmU8(_) => {},
                }
            },

            // `IntNegate` is signed-only — checked at runtime by the
            // dispatcher. The `src == MIN` overflow case is also a
            // runtime abort.
            MicroOp::IntNegate(op) => {
                let size = op.ty.byte_width() as u32;
                self.check_frame_access(Some(pc), op.src, size);
                self.check_frame_access(Some(pc), op.dst, size);
            },

            MicroOp::IntCast(op) => {
                // Note: the Move bytecode permits casting from one integer type to self, effectively a no-op.
                // Therefore we must NOT ban it here.
                self.check_frame_access(Some(pc), op.src, op.from.byte_width() as u32);
                self.check_frame_access(Some(pc), op.dst, op.to.byte_width() as u32);
            },

            // Comparison: `lhs` (and `rhs` slot, if any) are `rhs.byte_width()`
            // wide; `dst` is a 1-byte boolean. Both signed and unsigned
            // operands are valid.
            MicroOp::IntCmp(ref op) => {
                let size = op.rhs.byte_width() as u32;
                self.check_frame_access(Some(pc), op.lhs, size);
                if let Some(rhs_off) = op.rhs.slot_offset() {
                    self.check_frame_access(Some(pc), rhs_off, size);
                }
                self.check_frame_access_1(pc, op.dst);
            },

            MicroOp::ValueCmp(ref op) => {
                let size = self.type_size(pc, op.ty);
                self.check_frame_access(Some(pc), op.lhs, size);
                self.check_frame_access(Some(pc), op.rhs, size);
                self.check_frame_access_1(pc, op.dst);
            },
            MicroOp::ValueRefCmp(ref op) => {
                self.check_frame_access(Some(pc), op.lhs, 16);
                self.check_frame_access(Some(pc), op.rhs, 16);
                self.check_frame_access_1(pc, op.dst);
            },

            // Boolean logic: all operands are 1-byte `0`/`1` values.
            MicroOp::BoolNot { dst, src } => {
                self.check_frame_access_1(pc, src);
                self.check_frame_access_1(pc, dst);
            },
            MicroOp::BoolAnd { dst, lhs, rhs } | MicroOp::BoolOr { dst, lhs, rhs } => {
                self.check_frame_access_1(pc, lhs);
                self.check_frame_access_1(pc, rhs);
                self.check_frame_access_1(pc, dst);
            },

            MicroOp::Move { dst, src, size } => {
                self.check_nonzero_size(pc, size);
                self.check_frame_access(Some(pc), src, size);
                self.check_frame_access(Some(pc), dst, size);
            },

            MicroOp::Jump { target, .. } => {
                self.check_jump(pc, target);
            },

            MicroOp::JumpNotZeroU64 { target, src, .. } => {
                self.check_frame_access_8(pc, src);
                self.check_jump(pc, target);
            },

            MicroOp::JumpNotZeroByte { target, src, .. }
            | MicroOp::JumpZeroByte { target, src, .. } => {
                self.check_frame_access_1(pc, src);
                self.check_jump(pc, target);
            },

            // `lhs` and the `rhs` slot (if any) are `rhs.byte_width()` wide;
            // either signedness is allowed.
            MicroOp::JumpIntCmp(ref op) => {
                let size = op.rhs.byte_width() as u32;
                self.check_frame_access(Some(pc), op.lhs, size);
                if let Some(rhs_off) = op.rhs.slot_offset() {
                    self.check_frame_access(Some(pc), rhs_off, size);
                }
                self.check_jump(pc, op.target);
            },

            MicroOp::JumpValueCmp(ref op) => {
                let size = self.type_size(pc, op.ty);
                self.check_frame_access(Some(pc), op.lhs, size);
                self.check_frame_access(Some(pc), op.rhs, size);
                self.check_jump(pc, op.target);
            },
            MicroOp::JumpValueRefCmp(ref op) => {
                self.check_frame_access(Some(pc), op.lhs, 16);
                self.check_frame_access(Some(pc), op.rhs, 16);
                self.check_jump(pc, op.target);
            },

            MicroOp::JumpGreaterEqualU64Imm { target, src, .. } => {
                self.check_frame_access_8(pc, src);
                self.check_jump(pc, target);
            },

            MicroOp::JumpLessU64Imm { target, src, .. } => {
                self.check_frame_access_8(pc, src);
                self.check_jump(pc, target);
            },

            MicroOp::JumpGreaterU64Imm { target, src, .. } => {
                self.check_frame_access_8(pc, src);
                self.check_jump(pc, target);
            },

            MicroOp::JumpLessEqualU64Imm { target, src, .. } => {
                self.check_frame_access_8(pc, src);
                self.check_jump(pc, target);
            },

            MicroOp::JumpLessU64 {
                target, lhs, rhs, ..
            }
            | MicroOp::JumpGreaterEqualU64 {
                target, lhs, rhs, ..
            }
            | MicroOp::JumpNotEqualU64 {
                target, lhs, rhs, ..
            } => {
                self.check_frame_access_8(pc, lhs);
                self.check_frame_access_8(pc, rhs);
                self.check_jump(pc, target);
            },

            MicroOp::Return | MicroOp::ForceGC => {},

            MicroOp::Abort { code } => {
                self.check_frame_access_8(pc, code);
            },

            MicroOp::AbortMsg { code, message } => {
                self.check_frame_access_8(pc, code);
                self.check_frame_access_8(pc, message);
            },

            MicroOp::CallByName { .. }
            | MicroOp::CallByNameExempt { .. }
            | MicroOp::CallByPtr { .. }
            | MicroOp::CallByPtrExempt { .. } => {},

            MicroOp::CallNative { ref abi, .. } => {
                self.check_native_abi(pc, abi);
            },

            // ----- VecNew -----
            MicroOp::VecNew { dst } => {
                self.check_frame_access_8(pc, dst);
            },

            // ----- StoreImmVec: writes an 8-byte heap pointer to `dst` -----
            MicroOp::StoreImmVec { dst, .. } => {
                self.check_frame_access_8(pc, dst);
            },

            MicroOp::VecLen { dst, vec_ref } => {
                self.check_frame_access(Some(pc), vec_ref, 16);
                self.check_frame_access_8(pc, dst);
            },

            MicroOp::HeapMoveFrom8 { dst, heap_ptr, .. } => {
                self.check_frame_access_8(pc, heap_ptr);
                self.check_frame_access_8(pc, dst);
            },

            MicroOp::HeapMoveTo8 { heap_ptr, src, .. } => {
                self.check_frame_access_8(pc, heap_ptr);
                self.check_frame_access_8(pc, src);
            },

            MicroOp::EnumTestTag { dst, enum_ref, .. } => {
                self.check_frame_access(Some(pc), enum_ref, 16);
                self.check_frame_access_1(pc, dst);
            },

            MicroOp::EnumBorrowVariantFieldByTag { dst, enum_ref, .. } => {
                self.check_frame_access(Some(pc), enum_ref, 16);
                self.check_frame_access(Some(pc), dst, 16);
            },

            MicroOp::EnumCheckVariant { enum_ptr, .. } => {
                self.check_frame_access_8(pc, enum_ptr);
            },

            MicroOp::EnumNew {
                dst,
                descriptor_id,
                variant,
            } => {
                self.check_frame_access_8(pc, dst);
                self.check_enum_new(pc, descriptor_id, variant);
            },

            // Read's `dst` and write's `src` are both the size-wide frame slot
            // the value moves to/from; the checks are otherwise identical.
            MicroOp::HeapReadOffset {
                dst: value_slot,
                obj_ref,
                offset,
                size,
            }
            | MicroOp::HeapWriteOffset {
                obj_ref,
                offset,
                src: value_slot,
                size,
            } => {
                self.check_frame_access(Some(pc), obj_ref, 16);
                self.check_nonzero_size(pc, size);
                self.check_ref_offset_size_no_overflow(pc, offset, size);
                self.check_frame_access(Some(pc), value_slot, size);
            },

            // Read's `dst` and write's `src` are both the size-wide frame slot
            // the field value moves to/from; the checks are otherwise identical.
            MicroOp::EnumReadVariantFieldByTag {
                dst: value_slot,
                enum_ref,
                ref offsets,
                size,
            }
            | MicroOp::EnumWriteVariantFieldByTag {
                src: value_slot,
                enum_ref,
                ref offsets,
                size,
            } => {
                self.check_frame_access(Some(pc), enum_ref, 16);
                self.check_nonzero_size(pc, size);
                // Any tag may be selected at runtime, so every present offset
                // must keep `offset + size` within `u32`.
                for offset in offsets.iter().flatten() {
                    self.check_ref_offset_size_no_overflow(pc, *offset, size);
                }
                self.check_frame_access(Some(pc), value_slot, size);
            },

            MicroOp::DeepCopyHeapPtrs { base, ref pointers } => {
                // Map offsets are multiples of eight, so `base` must also be
                // aligned.
                if !base.0.is_multiple_of(8) {
                    self.err(
                        Some(pc),
                        format!("DeepCopyHeapPtrs: base {} is not 8-byte aligned", base.0),
                    );
                }
                match pointers {
                    OwnedPointers::OneSlot(offset) => {
                        if !offset.is_multiple_of(8) {
                            self.err(
                                Some(pc),
                                format!(
                                    "DeepCopyHeapPtrs: offset {} is not 8-byte aligned",
                                    offset
                                ),
                            );
                        }
                        match base.0.checked_add(*offset) {
                            Some(slot) => self.check_frame_access(Some(pc), FrameOffset(slot), 8),
                            None => self.err(
                                Some(pc),
                                format!(
                                    "DeepCopyHeapPtrs: base {} + offset {} overflows",
                                    base.0, offset
                                ),
                            ),
                        }
                    },
                    // The map's full extent must fit in frame data accessible from
                    // `base`.
                    OwnedPointers::Map(pointers) => {
                        self.check_frame_access(Some(pc), base, pointers.end());
                        if let Err(err) =
                            pointers.check(self.provider, pointers.end(), &mut self.checked_layouts)
                        {
                            self.err(
                                Some(pc),
                                format!("DeepCopyHeapPtrs: invalid pointer map: {}", err),
                            );
                        }
                    },
                }
            },

            // ----- Vec push/pop: vec_ref (16B fat pointer) + variable-width slot -----
            MicroOp::VecPushBack {
                vec_ref,
                elem,
                elem_size,
                descriptor_id,
            } => {
                self.check_frame_access(Some(pc), vec_ref, 16);
                self.check_nonzero_size(pc, elem_size);
                self.check_frame_access(Some(pc), elem, elem_size);
                self.check_vector_descriptor(pc, "VecPushBack", descriptor_id, elem_size);
            },

            MicroOp::VecPopBack {
                dst,
                vec_ref,
                elem_size,
            } => {
                self.check_frame_access(Some(pc), vec_ref, 16);
                self.check_nonzero_size(pc, elem_size);
                self.check_frame_access(Some(pc), dst, elem_size);
            },

            // ----- Vec indexed load/store -----
            MicroOp::VecLoadElem {
                dst,
                vec_ref,
                idx,
                elem_size,
            } => {
                self.check_frame_access(Some(pc), vec_ref, 16);
                self.check_frame_access_8(pc, idx);
                self.check_nonzero_size(pc, elem_size);
                self.check_frame_access(Some(pc), dst, elem_size);
            },

            MicroOp::VecStoreElem {
                vec_ref,
                idx,
                src,
                elem_size,
            } => {
                self.check_frame_access(Some(pc), vec_ref, 16);
                self.check_frame_access_8(pc, idx);
                self.check_nonzero_size(pc, elem_size);
                self.check_frame_access(Some(pc), src, elem_size);
            },

            MicroOp::VecPack(ref op) => {
                self.check_frame_access_8(pc, op.dst);
                self.check_nonzero_size(pc, op.elem_size);
                for &src in &op.srcs {
                    self.check_frame_access(Some(pc), src, op.elem_size);
                }
                self.check_vector_descriptor(pc, "VecPack", op.descriptor_id, op.elem_size);
            },

            MicroOp::VecUnpack(ref op) => {
                self.check_frame_access_8(pc, op.src);
                self.check_nonzero_size(pc, op.elem_size);
                for &dst in &op.dsts {
                    self.check_frame_access(Some(pc), dst, op.elem_size);
                }
            },

            MicroOp::VecSwap {
                vec_ref,
                idx_a,
                idx_b,
                elem_size,
            } => {
                self.check_frame_access(Some(pc), vec_ref, 16);
                self.check_frame_access_8(pc, idx_a);
                self.check_frame_access_8(pc, idx_b);
                self.check_nonzero_size(pc, elem_size);
            },

            // ----- Borrow producing fat pointer (16B dst) -----
            MicroOp::VecBorrow {
                dst,
                vec_ref,
                idx,
                elem_size,
            } => {
                self.check_frame_access(Some(pc), vec_ref, 16);
                self.check_frame_access_8(pc, idx);
                self.check_nonzero_size(pc, elem_size);
                self.check_frame_access(Some(pc), dst, 16);
            },

            MicroOp::SlotBorrow { dst, local } => {
                // SlotBorrow forms a fat pointer without dereferencing `local`.
                // Check its base as a one-byte data-region access, excluding
                // metadata and the callee region. The op carries no size, so a
                // borrowed value extending past the data region is not rejected
                // if its base is in bounds.
                self.check_data_region_access(pc, "SlotBorrow local", local, 1);
                self.check_frame_access(Some(pc), dst, 16);
            },

            MicroOp::HeapBorrow { dst, obj_ref, .. } => {
                self.check_frame_access(Some(pc), obj_ref, 16);
                self.check_frame_access(Some(pc), dst, 16);
            },

            MicroOp::ReadRef { dst, ref_ptr, size } => {
                self.check_frame_access(Some(pc), ref_ptr, 16);
                self.check_nonzero_size(pc, size);
                self.check_frame_access(Some(pc), dst, size);
            },

            MicroOp::WriteRef { ref_ptr, src, size } => {
                self.check_frame_access(Some(pc), ref_ptr, 16);
                self.check_nonzero_size(pc, size);
                self.check_frame_access(Some(pc), src, size);
            },

            MicroOp::DeriveRefOffsetImm {
                dst_ref, src_ref, ..
            } => {
                self.check_frame_access(Some(pc), src_ref, 16);
                self.check_frame_access(Some(pc), dst_ref, 16);
            },

            MicroOp::ReadRefOffset {
                dst,
                ref_ptr,
                offset,
                size,
            } => {
                self.check_frame_access(Some(pc), ref_ptr, 16);
                self.check_nonzero_size(pc, size);
                self.check_ref_offset_size_no_overflow(pc, offset, size);
                self.check_frame_access(Some(pc), dst, size);
            },

            MicroOp::WriteRefOffset {
                ref_ptr,
                offset,
                src,
                size,
            } => {
                self.check_frame_access(Some(pc), ref_ptr, 16);
                self.check_nonzero_size(pc, size);
                self.check_ref_offset_size_no_overflow(pc, offset, size);
                self.check_frame_access(Some(pc), src, size);
            },

            // ----- Heap object instructions -----
            MicroOp::HeapNew { dst, descriptor_id } => {
                self.check_frame_access_8(pc, dst);
                self.check_descriptor_variant(
                    pc,
                    "HeapNew",
                    descriptor_id,
                    |inner| {
                        matches!(
                            inner,
                            ObjectDescriptorInner::Struct { .. }
                                | ObjectDescriptorInner::Enum { .. }
                        )
                    },
                    "a Struct or Enum",
                );
            },

            MicroOp::HeapMoveToImm8 { heap_ptr, .. } => {
                self.check_frame_access_8(pc, heap_ptr);
            },

            MicroOp::HeapMoveFrom {
                dst,
                heap_ptr,
                size,
                ..
            } => {
                self.check_frame_access_8(pc, heap_ptr);
                self.check_nonzero_size(pc, size);
                self.check_frame_access(Some(pc), dst, size);
            },

            MicroOp::HeapMoveTo {
                heap_ptr,
                src,
                size,
                ..
            } => {
                self.check_frame_access_8(pc, heap_ptr);
                self.check_nonzero_size(pc, size);
                self.check_frame_access(Some(pc), src, size);
            },

            MicroOp::PackClosure(ref op) => self.verify_pack_closure(pc, op),
            MicroOp::CallClosure(ref op) => self.verify_call_closure(pc, op),

            MicroOp::Exists { addr, ty: _, dst } => {
                // Exists writes a bool.
                self.check_frame_access(Some(pc), addr, 32);
                self.check_frame_access_1(pc, dst);
            },
            MicroOp::MoveFrom { addr, ty: _, dst } => {
                // MoveFrom writes an 8-byte owned heap pointer.
                self.check_frame_access(Some(pc), addr, 32);
                self.check_frame_access_8(pc, dst);
            },
            MicroOp::BorrowGlobal { addr, ty: _, dst }
            | MicroOp::BorrowGlobalMut { addr, ty: _, dst } => {
                // Both produce a reference, i.e. a 16-byte fat pointer.
                self.check_frame_access(Some(pc), addr, 32);
                self.check_frame_access(Some(pc), dst, 16);
            },
            MicroOp::MoveTo {
                signer_ref,
                ty: _,
                src,
            } => {
                // `signer_ref` is a 16-byte `&signer` fat pointer; `src` is an
                // 8-byte owned heap pointer to the resource value.
                self.check_frame_access(Some(pc), signer_ref, 16);
                self.check_frame_access_8(pc, src);
            },
        }
    }

    fn verify_pack_closure(&mut self, pc: usize, op: &PackClosureOp) {
        // Destination: 8-byte heap pointer slot for the closure heap object.
        self.check_frame_access_8(pc, op.dst);
        // The closure heap object uses the implicit reserved
        // `CLOSURE_DESCRIPTOR_ID` (no per-op field). Every provider installs
        // `Closure` at this slot; assert to catch internal regressions.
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
        // captured_data_descriptor_id and `captured` must agree on emptiness:
        // a captured-data object is allocated iff at least one value is
        // captured.
        match (op.captured_data_descriptor_id, op.captured.is_empty()) {
            (None, true) => {},
            (Some(id), false) => {
                // Pointer-free captures use the reserved `Trivial` slot;
                // pointer-bearing ones use a `CapturedData` descriptor whose
                // heap-pointer offsets must lie within the values region so GC
                // traces stay in bounds. One lookup validates both.
                match self.provider.descriptor(id).map(|d| d.inner()) {
                    None => self.err(
                        Some(pc),
                        format!("PackClosure: unknown descriptor_id {}", id),
                    ),
                    Some(ObjectDescriptorInner::Trivial) => {},
                    Some(ObjectDescriptorInner::CapturedData { pointers }) => {
                        // `check` also requires the map to end within the
                        // values region.
                        self.check_pointer_maps(
                            pc,
                            "PackClosure",
                            id,
                            std::slice::from_ref(pointers),
                            op.values_size,
                        );
                    },
                    Some(_) => self.err(
                        Some(pc),
                        format!(
                            "PackClosure: descriptor_id {} is not a Trivial or CapturedData",
                            id
                        ),
                    ),
                }
            },
            (Some(id), true) => {
                self.err(
                    Some(pc),
                    format!(
                        "PackClosure: captured_data_descriptor_id {} provided but no captures",
                        id
                    ),
                );
            },
            (None, false) => {
                self.err(
                    Some(pc),
                    "PackClosure: captured non-empty but captured_data_descriptor_id is None"
                        .to_string(),
                );
            },
        }
        // The captured-data object records the layout of its values, so the
        // layout must be present exactly when there are captures.
        if op.captured_layout_id.is_some() == op.captured.is_empty() {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: captured_layout_id {:?} does not match {} captures",
                    op.captured_layout_id,
                    op.captured.len()
                ),
            );
        }
        // Captured sources: verify each (offset, size) is in-bounds.
        for slot in &op.captured {
            self.check_nonzero_size(pc, slot.size);
            self.check_frame_access(Some(pc), slot.offset, slot.size);
        }
        // Captured count must match the mask.
        let captured_count = op.mask.count_ones() as usize;
        if op.captured.len() != captured_count {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: captured list length {} does not match mask captured count {}",
                    op.captured.len(),
                    captured_count
                ),
            );
        }
        // For Resolved targets the mask must not set bits beyond the
        // callee's parameter count, and the callee's parameter count must
        // fit in the u64 mask.
        match &op.func_ref {
            ClosureFuncRef::Resolved(func_ptr) => {
                let callee = unsafe { func_ptr.as_ref_unchecked() };
                let param_count = callee.param_slots.len();
                if param_count > 64 {
                    self.err(
                        Some(pc),
                        format!(
                            "PackClosure: callee has {} params, exceeds 64-bit mask capacity",
                            param_count
                        ),
                    );
                }
                if param_count < 64 && op.mask >> param_count != 0 {
                    self.err(
                        Some(pc),
                        format!(
                            "PackClosure: mask 0x{:x} sets bits beyond callee param count {}",
                            op.mask, param_count
                        ),
                    );
                }
                // Each captured slot's size AND alignment must match the
                // corresponding callee parameter's: the runtime writes captured
                // values using the slot's `(size, align)` but reads them back at
                // the callee parameter's natural-aligned offset, so a mismatch
                // (even with equal sizes) desyncs the write and read layouts and
                // can read past the values region. The captured list is in
                // mask-bit-set order through the param list.
                let mut k = 0usize;
                for (i, param_slot) in callee.param_slots.iter().enumerate() {
                    if (op.mask >> i) & 1 != 0 {
                        if let Some(slot) = op.captured.get(k) {
                            if slot.size != param_slot.size {
                                self.err(
                                    Some(pc),
                                    format!(
                                        "PackClosure: captured[{}].size {} != callee param_slots[{}].size {}",
                                        k, slot.size, i, param_slot.size,
                                    ),
                                );
                            }
                            if slot.align != param_slot.align {
                                self.err(
                                    Some(pc),
                                    format!(
                                        "PackClosure: captured[{}].align {} != callee param_slots[{}].align {}",
                                        k, slot.align, i, param_slot.align,
                                    ),
                                );
                            }
                        }
                        k += 1;
                    }
                }
            },
            ClosureFuncRef::Unresolved(_) => {
                // Symbolic target: the callee isn't materialized here, so the
                // callee-dependent checks (param count, mask range, captured
                // layout bounds, provided-arg sizes) are deferred to call time
                // against the resolved callee. The mask/captured-count agreement
                // checked above still applies.
            },
        }
        // `values_size` must equal the natural-aligned captured layout size:
        // the runtime writes captured values at those fixed offsets, so a
        // smaller size would let writes run out of bounds.
        let expected_values_size =
            captured_values_size(op.captured.iter().map(|slot| (slot.size, slot.align)));
        if op.values_size != expected_values_size {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: values_size {} != captured layout size {}",
                    op.values_size, expected_values_size
                ),
            );
        }
        self.verify_captured_layout(pc, op);
    }

    /// Checks that the captured-values layout describes the values region
    /// `PackClosure` writes. Serialization and equality read the captures
    /// through this layout, and the GC traces them through the captured-data
    /// descriptor, so the two must agree with each other and with the packed
    /// slots.
    fn verify_captured_layout(&mut self, pc: usize, op: &PackClosureOp) {
        // Presence is checked by the caller.
        let Some(id) = op.captured_layout_id else {
            return;
        };
        let Some(layout) = self.provider.layout(id) else {
            self.err(
                Some(pc),
                format!("PackClosure: unknown captured_layout_id {:?}", id),
            );
            return;
        };
        let LayoutKind::Struct { fields } = &layout.kind else {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: captured_layout_id {:?} is not a struct layout",
                    id
                ),
            );
            return;
        };
        if fields.len() != op.captured.len() {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: captured layout has {} fields for {} captures",
                    fields.len(),
                    op.captured.len()
                ),
            );
            return;
        }
        if layout.size != op.values_size {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: captured layout size {} != values_size {}",
                    layout.size, op.values_size
                ),
            );
        }
        let mut cursor = 0usize;
        for (k, (field, slot)) in fields.iter().zip(&op.captured).enumerate() {
            let (offset, next) =
                next_captured_value_offset(cursor, slot.size as usize, slot.align as usize);
            cursor = next;
            if field.offset as usize != offset {
                self.err(
                    Some(pc),
                    format!(
                        "PackClosure: captured layout field {} at offset {} != packed offset {}",
                        k, field.offset, offset
                    ),
                );
            }
            match self.provider.layout(field.id) {
                Some(field_layout)
                    if field_layout.size == slot.size && field_layout.align == slot.align => {},
                Some(field_layout) => self.err(
                    Some(pc),
                    format!(
                        "PackClosure: captured layout field {} is ({}, {}) but captured[{}] is ({}, {})",
                        k, field_layout.size, field_layout.align, k, slot.size, slot.align
                    ),
                ),
                None => self.err(
                    Some(pc),
                    format!(
                        "PackClosure: captured layout field {} has unknown layout {:?}",
                        k, field.id
                    ),
                ),
            }
        }

        // A missed capture pointer can dangle after GC. Check the layout map
        // against its fields and the descriptor map against that layout map.
        if let Err(err) =
            PointerMap::check_struct_layout(self.provider, id, &mut self.checked_layouts)
        {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: captured layout {:?} has an invalid pointer map: {}",
                    id, err
                ),
            );
        }
        let empty = PointerMap::empty();
        let traced = match op
            .captured_data_descriptor_id
            .and_then(|desc_id| self.provider.descriptor(desc_id))
            .map(|desc| desc.inner())
        {
            Some(ObjectDescriptorInner::Trivial) => &empty,
            Some(ObjectDescriptorInner::CapturedData { pointers }) => pointers,
            // A missing or wrong-kind descriptor is reported by the caller.
            Some(
                ObjectDescriptorInner::Closure
                | ObjectDescriptorInner::Vector { .. }
                | ObjectDescriptorInner::Struct { .. }
                | ObjectDescriptorInner::Enum { .. },
            )
            | None => return,
        };
        if fields.pointers() != traced {
            self.err(
                Some(pc),
                format!(
                    "PackClosure: captured layout pointer map {:?} != descriptor pointer map {:?}",
                    fields.pointers(),
                    traced
                ),
            );
        }

        // A resolved target's captured parameters must have the captures'
        // layouts.
        if let ClosureFuncRef::Resolved(func_ptr) = &op.func_ref {
            let callee = unsafe { func_ptr.as_ref_unchecked() };
            let captured_params = callee
                .param_tys
                .iter()
                .enumerate()
                .filter(|&(i, _)| i < 64 && (op.mask >> i) & 1 != 0)
                .map(|(_, &ty)| ty);
            for (k, (field, ty)) in fields.iter().zip(captured_params).enumerate() {
                if self.provider.layout_id(ty) != Some(field.id) {
                    self.err(
                        Some(pc),
                        format!(
                            "PackClosure: captured layout field {} is layout {:?} but the callee's parameter has {:?}",
                            k,
                            field.id,
                            self.provider.layout_id(ty)
                        ),
                    );
                }
            }
        }
    }

    fn verify_call_closure(&mut self, pc: usize, op: &CallClosureOp) {
        // Operands must stay in the caller's data region: parameter writes
        // must not overwrite arguments still to be read, and the closure
        // pointer must remain in its GC root slot for re-reading after resolution.
        self.check_data_region_access(pc, "CallClosure closure", op.closure_src, 8);
        for slot in &op.provided_args {
            self.check_nonzero_size(pc, slot.size);
            self.check_data_region_access(pc, "CallClosure provided arg", slot.offset, slot.size);
        }
    }

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn err(&mut self, pc: Option<usize>, msg: impl Into<String>) {
        self.errors.push(VerificationError {
            func_name: self.func.name().to_string(),
            pc,
            message: msg.into(),
        });
    }

    fn check_frame_access(&mut self, pc: Option<usize>, offset: FrameOffset, size: u32) {
        let offset = offset.0 as usize;
        let width = size as usize;
        let end = match offset.checked_add(width) {
            Some(e) => e,
            None => {
                self.err(pc, format!("access at offset {} overflows", offset));
                return;
            },
        };
        self.check_frame_range(pc, offset, end);
    }

    /// Same as [`Self::check_frame_access`], for the bytes `[offset, end)`.
    fn check_frame_range(&mut self, pc: Option<usize>, offset: usize, end: usize) {
        if end > self.func.extended_frame_size {
            self.err(
                pc,
                format!(
                    "access [{}, {}) exceeds extended_frame_size {}",
                    offset, end, self.func.extended_frame_size
                ),
            );
            return;
        }

        let meta_start = self.func.param_and_local_sizes_sum;
        let meta_end = self.func.param_and_local_sizes_sum + FRAME_METADATA_SIZE;
        if offset < meta_end && meta_start < end {
            self.err(
                pc,
                format!(
                    "access [{}, {}) overlaps metadata [{}, {})",
                    offset, end, meta_start, meta_end
                ),
            );
        }
    }

    /// In-memory byte width of a value-comparison operand. The compared value
    /// occupies this many bytes at its slot; for vectors the slot holds an
    /// 8-byte pointer that the comparison reads through. Records an error and
    /// returns `0` when the type's layout is unavailable, so the caller's
    /// bounds check still fails the function (via the recorded error) rather
    /// than passing on an unknown size.
    fn type_size(&mut self, pc: usize, ty: InternedType) -> u32 {
        match self.provider.size_and_align(ty) {
            Some((size, _align)) => size,
            None => {
                self.err(
                    Some(pc),
                    "value comparison operand type has no known layout",
                );
                0
            },
        }
    }

    /// Checks that `[offset, offset + size)` fits in the data region
    /// `[0, param_and_local_sizes_sum)`, excluding metadata and the callee region.
    fn check_data_region_access(&mut self, pc: usize, what: &str, offset: FrameOffset, size: u32) {
        let start = offset.0 as usize;
        let data_end = self.func.param_and_local_sizes_sum;
        if start
            .checked_add(size as usize)
            .is_none_or(|end| end > data_end)
        {
            self.err(
                Some(pc),
                format!(
                    "{what} at offset {start} (size {size}) is outside the data region [0, {data_end})"
                ),
            );
        }
    }

    fn check_frame_access_8(&mut self, pc: usize, offset: FrameOffset) {
        self.check_frame_access(Some(pc), offset, 8);
    }

    fn check_frame_access_1(&mut self, pc: usize, offset: FrameOffset) {
        self.check_frame_access(Some(pc), offset, 1);
    }

    /// Checks the native frame bound, verifies that each argument-map entry fits
    /// inside one argument, and checks the maps of resolved descriptors where their
    /// region sizes are known.
    fn check_native_abi(&mut self, pc: usize, abi: &NativeABI) {
        let pointers = abi.pointers();
        if let Err(err) = pointers.check(self.provider, abi.args_end(), &mut self.checked_layouts) {
            self.err(
                Some(pc),
                format!("native ABI: invalid pointer map: {}", err),
            );
        }
        // `NativeContext::arg_ptr_offsets` selects entries by argument. Each entry,
        // including the full extent of a nested struct, must belong to one
        // argument.
        traced_ranges(self.provider, pointers, &mut self.ranges);
        if let Some((start, end)) = first_range_outside(abi.args(), &self.ranges) {
            self.err(
                Some(pc),
                format!(
                    "native ABI: pointer map traces [{}, {}), which is not inside one arg",
                    start, end
                ),
            );
        }
        for &descriptor_id in abi.required_descriptors() {
            // The native ABI supplies descriptor IDs without expected kinds or
            // sizes.
            if let Some(desc) = self.provider.descriptor(descriptor_id) {
                self.check_object_pointer_maps(pc, "CallNative", descriptor_id, desc.inner());
            }
        }
        let callee_base = self.func.frame_size();
        let end = match callee_base.checked_add(abi.total_frame_size() as usize) {
            Some(e) => e,
            None => {
                self.err(Some(pc), "native slot region overflows usize");
                return;
            },
        };
        if end > self.func.extended_frame_size {
            self.err(
                Some(pc),
                format!(
                    "native slot region [{}, {}) exceeds extended_frame_size {}",
                    callee_base, end, self.func.extended_frame_size,
                ),
            );
        }
    }

    /// Verify an [`IntBinaryOp`]: dst and lhs are slots of width
    /// `op.rhs.byte_width()`; if rhs is a slot arm, its slot is checked too.
    fn check_int_binop_frame_access(&mut self, pc: usize, op: &IntBinaryOp) {
        let size = op.rhs.byte_width() as u32;
        self.check_frame_access(Some(pc), op.lhs, size);
        self.check_frame_access(Some(pc), op.dst, size);
        if let Some(rhs_off) = op.rhs.slot_offset() {
            self.check_frame_access(Some(pc), rhs_off, size);
        }
    }

    /// Checks `descriptor_id` for a vector allocation of element stride
    /// `elem_size`: it must be `Trivial`, or a `Vector` with a non-empty
    /// pointer-offset list and a matching `elem_size`. The sizes must agree
    /// because the GC strides the data region by the descriptor's `elem_size`,
    /// so a mismatch would trace past the allocation.
    fn check_vector_descriptor(
        &mut self,
        pc: usize,
        op: &str,
        descriptor_id: DescriptorId,
        elem_size: u32,
    ) {
        match self
            .provider
            .descriptor(descriptor_id)
            .map(|desc| desc.inner())
        {
            None => self.err(
                Some(pc),
                format!("{}: unknown descriptor_id {}", op, descriptor_id),
            ),
            Some(ObjectDescriptorInner::Vector {
                elem_size: descriptor_elem_size,
                elem_pointers,
            }) => {
                if elem_pointers.is_empty() {
                    self.err(
                        Some(pc),
                        format!(
                            "{}: descriptor_id {} is not a non-empty Vector or Trivial",
                            op, descriptor_id
                        ),
                    );
                } else if *descriptor_elem_size != elem_size {
                    self.err(
                        Some(pc),
                        format!(
                            "{}: elem_size {} does not match Vector descriptor_id {} elem_size {}",
                            op, elem_size, descriptor_id, descriptor_elem_size
                        ),
                    );
                } else {
                    self.check_pointer_maps(
                        pc,
                        op,
                        descriptor_id,
                        std::slice::from_ref(elem_pointers),
                        elem_size,
                    );
                }
            },
            Some(ObjectDescriptorInner::Trivial) => {},
            Some(
                ObjectDescriptorInner::Closure
                | ObjectDescriptorInner::Struct { .. }
                | ObjectDescriptorInner::Enum { .. }
                | ObjectDescriptorInner::CapturedData { .. },
            ) => self.err(
                Some(pc),
                format!(
                    "{}: descriptor_id {} is not a non-empty Vector or Trivial",
                    op, descriptor_id
                ),
            ),
        }
    }

    /// Check that `descriptor_id` resolves and its variant satisfies `pred`,
    /// then check its pointer maps. `op` names the calling micro-op and
    /// `expected` names the expected variant, both for the error message.
    fn check_descriptor_variant(
        &mut self,
        pc: usize,
        op: &str,
        descriptor_id: DescriptorId,
        pred: impl FnOnce(&ObjectDescriptorInner) -> bool,
        expected: &str,
    ) {
        match self.provider.descriptor(descriptor_id) {
            None => self.err(
                Some(pc),
                format!("{}: unknown descriptor_id {}", op, descriptor_id),
            ),
            Some(desc) if !pred(desc.inner()) => self.err(
                Some(pc),
                format!(
                    "{}: descriptor_id {} is not {}",
                    op, descriptor_id, expected
                ),
            ),
            Some(desc) => self.check_object_pointer_maps(pc, op, descriptor_id, desc.inner()),
        }
    }

    /// `EnumNew` allocates an enum object and stamps `tag` into it. The
    /// descriptor must be an `Enum`, and `tag` must name one of its variants
    fn check_enum_new(&mut self, pc: usize, descriptor_id: DescriptorId, tag: u64) {
        match self.provider.descriptor(descriptor_id) {
            None => self.err(
                Some(pc),
                format!("EnumNew: unknown descriptor_id {}", descriptor_id),
            ),
            Some(desc) => match desc.inner() {
                inner @ ObjectDescriptorInner::Enum {
                    variant_pointers, ..
                } => {
                    let variant_count = variant_pointers.len();
                    if tag as usize >= variant_count {
                        self.err(
                            Some(pc),
                            format!(
                                "EnumNew: tag {} out of range (descriptor {} has {} variants)",
                                tag, descriptor_id, variant_count
                            ),
                        );
                    }
                    self.check_object_pointer_maps(pc, "EnumNew", descriptor_id, inner);
                },
                ObjectDescriptorInner::Trivial
                | ObjectDescriptorInner::Closure
                | ObjectDescriptorInner::Vector { .. }
                | ObjectDescriptorInner::Struct { .. }
                | ObjectDescriptorInner::CapturedData { .. } => self.err(
                    Some(pc),
                    format!("EnumNew: descriptor_id {} is not an Enum", descriptor_id),
                ),
            },
        }
    }

    /// Bounds struct maps by payload size, vector maps by element size, and enum
    /// maps by the payload after the tag. A captured-data descriptor can serve
    /// several values-region sizes, so its bound comes from the use site.
    fn check_object_pointer_maps(
        &mut self,
        pc: usize,
        op: &str,
        descriptor_id: DescriptorId,
        inner: &ObjectDescriptorInner,
    ) {
        match inner {
            ObjectDescriptorInner::Struct { size, pointers } => self.check_pointer_maps(
                pc,
                op,
                descriptor_id,
                std::slice::from_ref(pointers),
                *size,
            ),
            ObjectDescriptorInner::Vector {
                elem_size,
                elem_pointers,
            } => self.check_pointer_maps(
                pc,
                op,
                descriptor_id,
                std::slice::from_ref(elem_pointers),
                *elem_size,
            ),
            ObjectDescriptorInner::Enum {
                size,
                variant_pointers,
            } => {
                let variant_region = size.saturating_sub(ENUM_DATA_OFFSET as u32);
                self.check_pointer_maps(pc, op, descriptor_id, variant_pointers, variant_region);
            },
            ObjectDescriptorInner::Trivial
            | ObjectDescriptorInner::Closure
            | ObjectDescriptorInner::CapturedData { .. } => {},
        }
    }

    /// Runs [`PointerMap::check`] on the maps of descriptor `descriptor_id`
    /// against a region of `region_size` bytes, unless this function already
    /// checked them against that size.
    fn check_pointer_maps(
        &mut self,
        pc: usize,
        op: &str,
        descriptor_id: DescriptorId,
        maps: &[PointerMap],
        region_size: u32,
    ) {
        if !self.checked_maps.insert((descriptor_id, region_size)) {
            return;
        }
        for pointers in maps {
            if let Err(err) = pointers.check(self.provider, region_size, &mut self.checked_layouts)
            {
                self.err(
                    Some(pc),
                    format!(
                        "{}: descriptor_id {} has an invalid pointer map: {}",
                        op, descriptor_id, err
                    ),
                );
            }
        }
    }

    /// Validates the map against the extended frame and checks each entry against
    /// frame access rules. Retains its ranges in `self.ranges`.
    fn check_frame_map(&mut self, pc: Option<usize>, what: &str, map: &PointerMap) {
        // A frame larger than `u32::MAX` bytes cannot be addressed by a
        // `FrameOffset`; the access checks below report anything past the
        // frame.
        let region_size = u32::try_from(self.func.extended_frame_size).unwrap_or(u32::MAX);
        if let Err(err) = map.check(self.provider, region_size, &mut self.checked_layouts) {
            self.err(pc, format!("{}: invalid pointer map: {}", what, err));
        }
        traced_ranges(self.provider, map, &mut self.ranges);
        let ranges = std::mem::take(&mut self.ranges);
        for &(start, end) in &ranges {
            self.check_frame_range(pc, start, end);
        }
        self.ranges = ranges;
    }

    // TODO(metering): validate branch gas fields are populated.
    fn check_jump(&mut self, pc: usize, target: CodeOffset) {
        let code_len = self.func.code.ops().len();
        if (target.0 as usize) >= code_len {
            self.err(
                Some(pc),
                format!(
                    "jump target {} out of bounds (code length {})",
                    target.0, code_len,
                ),
            );
        }
    }

    fn check_nonzero_size(&mut self, pc: usize, size: u32) {
        if size == 0 {
            self.err(Some(pc), "size must be > 0");
        }
    }

    /// Requires `offset + size` to fit in `u32`, so the access window
    /// `[offset, offset + size)` cannot wrap.
    fn check_ref_offset_size_no_overflow(&mut self, pc: usize, offset: u32, size: u32) {
        if offset.checked_add(size).is_none() {
            self.err(
                Some(pc),
                format!("offset {} + size {} overflows u32", offset, size),
            );
        }
    }
}

/// Panics with the verifier's findings unless `function` verifies cleanly.
pub fn assert_verified<P: DescriptorProvider + LayoutProvider + ?Sized>(
    function: &Function,
    provider: &P,
) {
    let errors = verify_function(function, provider);
    assert!(
        errors.is_empty(),
        "verification failed:\n{}",
        errors
            .iter()
            .map(|e| format!("  {}", e))
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Collects half-open entry ranges in offset order. A slot covers 8 bytes and a
/// nested value covers its full layout. Missing layouts already produce a map
/// validation error and are skipped here.
fn traced_ranges<P: LayoutProvider + ?Sized>(
    provider: &P,
    map: &PointerMap,
    ranges: &mut Vec<(usize, usize)>,
) {
    ranges.clear();
    // Two `u32`s widened to `usize` cannot overflow on a 64-bit target.
    ranges.extend(map.entries().filter_map(|entry| match entry {
        MapEntry::Slot(offset) => Some((offset as usize, offset as usize + 8)),
        MapEntry::Nested(value) => {
            let layout = provider.layout(value.layout)?;
            Some((
                value.offset as usize,
                value.offset as usize + layout.size as usize,
            ))
        },
    }));
}

/// Returns the first overlapping pair. The ranges in `sorted` are ordered and
/// disjoint. For each input range, only the first candidate ending after its start
/// needs testing. If that candidate starts too late, every later one does too.
fn first_overlap(
    ranges: &[(usize, usize)],
    sorted: &[(usize, usize)],
) -> Option<((usize, usize), (usize, usize))> {
    ranges.iter().find_map(|&range| {
        let candidate = sorted.partition_point(|&(_, end)| end <= range.0);
        sorted
            .get(candidate)
            .filter(|&&(start, _)| start < range.1)
            .map(|&other| (range, other))
    })
}

/// Returns the first range that falls outside a single argument slot. Both lists
/// are ordered and disjoint within themselves, so the argument cursor only moves
/// forward.
fn first_range_outside(args: &[FrameSlot], ranges: &[(usize, usize)]) -> Option<(usize, usize)> {
    let arg_end = |arg: &FrameSlot| arg.offset as usize + arg.size as usize;
    let mut arg_index = 0;
    for &(start, end) in ranges {
        while args.get(arg_index).is_some_and(|arg| arg_end(arg) <= start) {
            arg_index += 1;
        }
        let inside = args
            .get(arg_index)
            .is_some_and(|arg| arg.offset as usize <= start && end <= arg_end(arg));
        if !inside {
            return Some((start, end));
        }
    }
    None
}
