// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Lowers stackless exec IR to micro-ops.

use super::{
    context::{
        concrete_type_size, resolve_variant_field_access, CallSiteInfo, LoweringContext, TypedSlot,
        VariantFieldAccess,
    },
    gc_layout::pointer_map_of_types,
    lower_utils::ranges_overlap,
    parallel_copy, LoweringError,
};
use crate::{
    gas::{self, CostResolver},
    stackless_exec_ir::{
        instr_utils::{clobbers_transfer, for_each_value_use, is_fallthrough_terminator},
        BinaryOp, FunctionIR, ImmValue, Instr, Label, NamedSlot, ReentrancyCheck, TransferPosition,
        UnaryOp,
    },
};
use mono_move_core::{
    native::{FrameSlot, NativeABI},
    types::{is_closed_type, strip_ref, view_type, view_type_list, InternedType, Type},
    BytecodeOffset, CallClosureOp, ClosureFuncRef, CmpKind, CodeOffset, DescriptorId,
    FrameLayoutInfo, FrameOffset, IntBinaryOp, IntCastOp, IntCmpOp, IntNegateOp, IntOperand,
    IntShiftOp, IntTy, JumpIntCmpOp, JumpValueCmpOp, JumpValueRefCmpOp, LayoutKind, LayoutProvider,
    MicroOp, PackClosureOp, PointerMap, SafePointEntry, ShiftOperand, SizedSlot, VMInternalError,
    VMResult, ValueCmpOp, ValueRefCmpOp, VecPackOp, VecUnpackOp, FRAME_METADATA_SIZE,
};
use move_binary_format::file_format::{
    ConstantPoolIndex, FieldHandleIndex, VariantFieldHandleIndex,
};

/// Validates that a primitive constant's BCS bytes are exactly `N` wide and
/// returns them as a fixed array. Fixed-width integers and `address` encode
/// with no length prefix, so these bytes are already the in-memory
/// representation the matching `StoreImm` expects.
fn const_imm<const N: usize>(idx: ConstantPoolIndex, bytes: &[u8]) -> VMResult<[u8; N]> {
    bytes.try_into().map_err(|_| {
        VMInternalError::new(LoweringError::LdConstBadLength {
            idx: idx.0,
            expected: N,
            got: bytes.len(),
        })
    })
}

/// Temporary result of lowering a function to micro-ops.
pub(super) struct LoweredFunction {
    pub code: Vec<MicroOp>,
    /// Originating bytecode offset of each micro-op, parallel to `code`:
    /// every micro-op inherits its IR instruction's origin.
    pub origins: Vec<BytecodeOffset>,
    /// Static cost of the entry basic block.
    pub entry_gas: u64,
    /// One entry **per allocating micro-op only**, in code-offset order.
    /// Non-allocating PCs are not represented; the vector is sparse.
    /// Each entry's `code_offset` indexes directly into `code`.
    pub safe_points: Vec<SafePointEntry>,
    /// Maximum scratch bytes required by any `Instr::Ret`, including padding.
    pub scratch_size: u32,
}

/// TODO(cleanup): move this constant into a shared location and reuse elsewhere.
/// Byte width of an enum value in a frame slot: an 8-byte heap pointer.
const ENUM_PTR_SIZE: u32 = 8;

/// Lower a slot-allocated function to its micro-op form.
pub(super) fn lower_function(
    func_ir: &FunctionIR,
    ctx: &LoweringContext,
) -> VMResult<LoweredFunction> {
    let mut state = LoweringState::new(func_ir, ctx);
    for (block_idx, block) in func_ir.blocks.iter().enumerate() {
        // Transfer slots are block-local.
        debug_assert!(
            state.transfer_bindings.iter().all(Option::is_none),
            "transfer_bindings not fully cleared at block boundary",
        );
        debug_assert!(
            state.pending_def_binds.is_empty(),
            "pending_def_binds not committed at block boundary",
        );
        state.transfer_bindings.fill(None);
        state.label_map[block.label.0 as usize] = Some(state.out_buf.len() as u32);
        // Resolve this block's cost formula to concrete gas for this instantiation.
        state.block_costs[block.label.0 as usize] =
            state.resolve_block_cost(&func_ir.block_costs[block.label.0 as usize])?;
        for (instr, origin) in block.instrs.iter_with_origins() {
            state.current_origin = origin;
            state.begin_step();
            state.lower_instr(func_ir, instr)?;
            state.commit_transfer_bindings_after(instr);
            state.emit_staged_deep_copy()?;
        }
        // Record a conditional branch's fallthrough block (the next in emission
        // order) on its fixup, so `fixup_branches` can write that block's cost
        // into the jump's `gas_fallthrough`.
        if block.instrs.last().is_some_and(is_fallthrough_terminator) {
            let fallthrough = func_ir
                .blocks
                .get(block_idx + 1)
                .ok_or(LoweringError::FinalBlockNoFallthrough)?;
            let fixup = state
                .branch_fixups
                .last_mut()
                .expect("conditional terminator must have pushed a branch fixup");
            fixup.fallthrough_label = Some(fallthrough.label);
        }
    }
    state.fixup_branches()?;
    debug_assert_eq!(
        state.origins_buf.len(),
        state.out_buf.len(),
        "emit stamps one origin per micro-op"
    );
    let entry_gas = func_ir
        .blocks
        .first()
        .map(|entry| state.block_costs[entry.label.0 as usize])
        .unwrap_or_default();
    Ok(LoweredFunction {
        code: state.out_buf,
        origins: state.origins_buf,
        entry_gas,
        safe_points: state.pending_safe_points,
        scratch_size: state.scratch_size,
    })
}

/// A branch micro-op awaiting target resolution and gas fill-in.
struct BranchFixup {
    /// Index in `out_buf` of the branch micro-op.
    idx: usize,
    /// For a conditional branch, the label of the fallthrough block (the next
    /// block in emission order). `None` for an unconditional branch.
    fallthrough_label: Option<Label>,
}

struct LoweringState<'a> {
    /// Read-only frame layout for the function being lowered.
    ctx: &'a LoweringContext<'a>,
    /// Output buffer. Micro-ops are appended in emit order.
    out_buf: Vec<MicroOp>,
    /// `Label(i)` → index in `out_buf` where block `i` begins. Dense
    /// (one entry per block); `None` until that block has been lowered.
    /// Read by `fixup_branches` to resolve branch targets after all
    /// blocks are emitted.
    label_map: Vec<Option<u32>>,
    /// `Label(i)` → static gas cost of block `i`, summed as the block lowers.
    /// Dense (one entry per block). Once the block loop has costed every block,
    /// `lower_function` reads it: `fixup_branches` copies each cost into the
    /// jumps targeting that block, and block 0's cost becomes `entry_gas`.
    block_costs: Vec<u64>,
    /// Branch micro-ops emitted with a placeholder label encoding (and
    /// placeholder gas). `fixup_branches` walks this list and rewrites each
    /// target to the real micro-op index from `label_map`, and fills in the
    /// jump's gas fields from the per-block costs.
    branch_fixups: Vec<BranchFixup>,
    /// Monotonic cursor into `ctx.call_sites`. Before a call is lowered,
    /// it points at *that* call's `CallSiteInfo`; immediately after the
    /// `CallFunc` op is emitted, it advances by one.
    call_site_cursor: usize,
    /// Monotonic cursor into `ctx.closure_pack_sites`; advances once per
    /// lowered `Instr::PackClosure`.
    closure_pack_cursor: usize,
    /// Monotonic cursor into `ctx.closure_call_sites`; advances once per
    /// lowered `Instr::CallClosure`.
    closure_call_cursor: usize,
    /// Types of the function IR's home (frame-resident) slots with the
    /// instantiation's type arguments substituted, indexed by Home slot id.
    home_slot_types: &'a [InternedType],
    /// `Some(TypedSlot)` while `NamedSlot::Transfer(j)` holds a fully-written
    /// live value visible to the GC; `None` otherwise. Length
    /// `ctx.num_transfer_positions`.
    transfer_bindings: Vec<Option<TypedSlot>>,
    /// Transfer bindings staged by the current IR instruction's defs and
    /// committed by `commit_transfer_bindings_after`. Each tuple is
    /// `(j, typed_slot)`: the Transfer position `j` and the value bound there.
    pending_def_binds: Vec<(TransferPosition, TypedSlot)>,
    /// `out_buf` index where the current step began. A step covers one IR instruction's micro-ops
    /// or a deep copy deferred until after it. `emit` accepts an allocating micro-op only at this
    /// index because `transfer_bindings` describe the frame only at the start of a step.
    step_start: usize,
    /// Pending `DeepCopyHeapPtrs` for the current IR instruction.
    staged_deep_copy: Option<MicroOp>,
    /// Safe-point entries in code-offset order. Populated by `emit`
    /// when `op.is_allocating()`.
    pending_safe_points: Vec<SafePointEntry>,
    /// Origin of each emitted micro-op, parallel to `out_buf`.
    origins_buf: Vec<BytecodeOffset>,
    /// Origin of the IR instruction currently being lowered; every micro-op
    /// it expands to inherits this offset.
    current_origin: BytecodeOffset,
    /// Maximum scratch bytes required by the `Instr::Ret`s lowered so far.
    scratch_size: u32,
}

impl gas::CostResolver for LoweringState<'_> {
    fn concrete_ty(&self, ty: InternedType) -> VMResult<InternedType> {
        LoweringState::concrete_ty(self, ty)
    }

    fn layouts(&self) -> &dyn LayoutProvider {
        self.ctx.layouts
    }
}

impl<'a> LoweringState<'a> {
    fn new(func_ir: &'a FunctionIR, ctx: &'a LoweringContext<'a>) -> Self {
        let num_transfer_positions = ctx.num_transfer_positions as usize;
        LoweringState {
            ctx,
            out_buf: Vec::new(),
            label_map: vec![None; func_ir.blocks.len()],
            block_costs: vec![0u64; func_ir.blocks.len()],
            branch_fixups: Vec::new(),
            call_site_cursor: 0,
            closure_pack_cursor: 0,
            closure_call_cursor: 0,
            home_slot_types: view_type_list(ctx.home_types),
            transfer_bindings: vec![None; num_transfer_positions],
            pending_def_binds: Vec::new(),
            step_start: 0,
            staged_deep_copy: None,
            pending_safe_points: Vec::new(),
            origins_buf: Vec::new(),
            current_origin: 0,
            scratch_size: 0,
        }
    }

    /// Substitutes the instantiation's type arguments into `ty`, producing a
    /// closed type; identity when `ty_args` is empty.
    fn concrete_ty(&self, ty: InternedType) -> VMResult<InternedType> {
        let ty = self.ctx.interner.subst_type(ty, self.ctx.ty_args)?;
        debug_assert!(
            is_closed_type(ty),
            "instruction-embedded type still open after substitution"
        );
        Ok(ty)
    }

    /// Per-field `(offset, size, align)` of a concrete struct type, read from
    /// its published value layout: byte offsets from the struct layout, and each
    /// field's size and alignment from its child layout. Errors if `struct_ty`
    /// has no published layout or is not a struct. `op` labels the caller.
    fn struct_field_layouts(
        &self,
        struct_ty: InternedType,
        op: &'static str,
    ) -> VMResult<Vec<(u32, u32, u32)>> {
        let layout = self
            .ctx
            .layouts
            .layout_by_ty(struct_ty)
            .ok_or(LoweringError::StructLayoutNotPopulated { op })?;
        let LayoutKind::Struct { fields } = &layout.kind else {
            return Err(VMInternalError::new(LoweringError::NominalTypeNotStruct {
                op,
            }));
        };
        fields
            .iter()
            .map(|f| {
                let child = self
                    .ctx
                    .layouts
                    .layout(f.id)
                    .ok_or(LoweringError::FieldLayoutIdUnresolved { op })?;
                Ok((f.offset, child.size, child.align))
            })
            .collect()
    }

    /// Resolve a `FieldHandleIndex` against the struct type `struct_ty`
    /// and return `(field_byte_offset, field_byte_size)`. Indexes the single
    /// field directly, resolving only its child layout — unlike
    /// [`Self::struct_field_layouts`], which builds the all-fields table that
    /// `Pack`/`Unpack` need.
    fn resolve_field(&self, struct_ty: InternedType, fh: FieldHandleIndex) -> VMResult<(u32, u32)> {
        let op = "field access";
        let layout = self
            .ctx
            .layouts
            .layout_by_ty(struct_ty)
            .ok_or(LoweringError::StructLayoutNotPopulated { op })?;
        let LayoutKind::Struct { fields } = &layout.kind else {
            return Err(VMInternalError::new(LoweringError::NominalTypeNotStruct {
                op,
            }));
        };
        let pos = self.ctx.module.field_position_at(fh) as usize;
        let field = fields
            .get(pos)
            .ok_or(LoweringError::FieldIndexOutOfRange { pos })?;
        let child = self
            .ctx
            .layouts
            .layout(field.id)
            .ok_or(LoweringError::FieldLayoutIdUnresolved { op })?;
        Ok((field.offset, child.size))
    }

    /// Resolve a fused inline-struct chain `path` into `(summed_field_offset,
    /// terminal_field_size)`: the byte offset of the deepest field relative to
    /// the chain's root, plus that field's byte size. Each step's owner is
    /// substituted to a concrete type before resolution, so the fold is
    /// instantiation-correct; the running offset is `checked_add`ed.
    fn resolve_field_path(
        &self,
        path: &[(InternedType, FieldHandleIndex)],
    ) -> VMResult<(u32, u32)> {
        if path.is_empty() {
            return Err(VMInternalError::new(LoweringError::EmptyFieldChain));
        }
        let mut sum: u32 = 0;
        let mut terminal_size: u32 = 0;
        for (owner, fh) in path {
            let (offset, size) = self.resolve_field(self.concrete_ty(*owner)?, *fh)?;
            sum = sum
                .checked_add(offset)
                .ok_or(LoweringError::FieldChainOffsetOverflow)?;
            terminal_size = size;
        }
        Ok((sum, terminal_size))
    }

    // --- Shared field-access emission (single-field and chain arms) ---

    /// Borrow of an inline-struct local's field: the field's absolute frame
    /// offset is compile-time, so no fat pointer is materialized.
    fn lower_local_field_borrow(
        &mut self,
        field_offset: u32,
        local: NamedSlot,
        dst: NamedSlot,
    ) -> VMResult<()> {
        let local_info = self.slot(local)?;
        let dst_info = self.def_slot(dst)?;
        self.emit(MicroOp::SlotBorrow {
            dst: dst_info.offset,
            local: FrameOffset(local_info.offset.0 + field_offset),
        })
    }

    /// By-value read of an inline-struct local's field: a frame move, plus a
    /// deep copy when the field is heap-backed.
    fn lower_local_field_read(
        &mut self,
        field: (u32, u32),
        local: NamedSlot,
        dst: NamedSlot,
    ) -> VMResult<()> {
        let (field_offset, field_size) = field;
        let local_info = self.slot(local)?;
        let dst_info = self.def_typed_slot(dst)?;
        let src = SizedSlot {
            offset: FrameOffset(local_info.offset.0 + field_offset),
            size: field_size,
            align: local_info.align,
        };
        self.emit_single_move(dst_info.slot.offset, src)?;
        self.stage_deep_copy(dst_info.ty, dst_info.slot.offset)
    }

    /// By-value write into an inline-struct local's field: a frame move.
    fn lower_local_field_write(
        &mut self,
        field: (u32, u32),
        local: NamedSlot,
        val: NamedSlot,
    ) -> VMResult<()> {
        let (field_offset, field_size) = field;
        let local_info = self.slot(local)?;
        let val_info = self.slot(val)?;
        let src = SizedSlot {
            offset: val_info.offset,
            size: field_size,
            align: val_info.align,
        };
        self.emit_single_move(FrameOffset(local_info.offset.0 + field_offset), src)
    }

    /// Borrow of a field through a reference: fold the field offset into the
    /// address compute in a single dispatch.
    fn lower_ref_field_borrow(
        &mut self,
        field_offset: u32,
        src: NamedSlot,
        dst: NamedSlot,
    ) -> VMResult<()> {
        let src_info = self.slot(src)?;
        let dst_info = self.def_slot(dst)?;
        self.emit(MicroOp::DeriveRefOffsetImm {
            dst_ref: dst_info.offset,
            src_ref: src_info.offset,
            offset: field_offset,
        })
    }

    /// By-value read of a field through a reference, plus a deep copy when
    /// the field is heap-backed.
    fn lower_ref_field_read(
        &mut self,
        field: (u32, u32),
        src: NamedSlot,
        dst: NamedSlot,
    ) -> VMResult<()> {
        let (field_offset, field_size) = field;
        let src_info = self.slot(src)?;
        let dst_info = self.def_typed_slot(dst)?;
        self.emit(MicroOp::ReadRefOffset {
            dst: dst_info.slot.offset,
            ref_ptr: src_info.offset,
            offset: field_offset,
            size: field_size,
        })?;
        self.stage_deep_copy(dst_info.ty, dst_info.slot.offset)
    }

    /// By-value write into a field through a reference.
    fn lower_ref_field_write(
        &mut self,
        field: (u32, u32),
        dst_ref: NamedSlot,
        val: NamedSlot,
    ) -> VMResult<()> {
        let (field_offset, field_size) = field;
        let ref_info = self.slot(dst_ref)?;
        let val_info = self.slot(val)?;
        self.emit(MicroOp::WriteRefOffset {
            ref_ptr: ref_info.offset,
            offset: field_offset,
            src: val_info.offset,
            size: field_size,
        })
    }

    /// Resolve a `VariantFieldHandleIndex` against `enum_ty`'s derived
    /// layout into a [`VariantFieldAccess`].
    fn resolve_variant_field(
        &self,
        enum_ty: InternedType,
        vfh: VariantFieldHandleIndex,
    ) -> VMResult<VariantFieldAccess> {
        resolve_variant_field_access(self.ctx.module, &self.ctx.enum_layouts, enum_ty, vfh)
    }

    fn transfer_binding(&self, position: TransferPosition) -> VMResult<TypedSlot> {
        self.transfer_bindings[position.0 as usize].ok_or_else(|| {
            VMInternalError::new(LoweringError::TransferReadWithoutDef {
                transfer: position.0,
            })
        })
    }

    fn slot(&self, slot: NamedSlot) -> VMResult<SizedSlot> {
        Ok(match slot {
            NamedSlot::Home(i) => self.ctx.home_slots[i.0 as usize],
            NamedSlot::Transfer(j) => self.transfer_binding(j)?.slot,
        })
    }

    /// Returns sized layout info for a destination slot.
    fn def_slot(&mut self, slot: NamedSlot) -> VMResult<SizedSlot> {
        Ok(self.def_typed_slot(slot)?.slot)
    }

    /// Resolves a destination slot to its sized layout and value type. For
    /// `NamedSlot::Transfer(j)`, stages a pending binding to arg position `j` of the
    /// upcoming call.
    fn def_typed_slot(&mut self, slot: NamedSlot) -> VMResult<TypedSlot> {
        Ok(match slot {
            NamedSlot::Home(i) => TypedSlot {
                slot: self.ctx.home_slots[i.0 as usize],
                ty: self.home_slot_types[i.0 as usize],
            },
            NamedSlot::Transfer(j) => {
                let call_site = &self.ctx.call_sites[self.call_site_cursor];
                let typed_slot = call_site.arg_slots[j.0 as usize];
                self.pending_def_binds.push((j, typed_slot));
                typed_slot
            },
        })
    }

    /// Resolves each `slot` to its [`SizedSlot`] frame layout.
    fn slots_to_sized_slots(&self, slots: &[NamedSlot]) -> VMResult<Vec<SizedSlot>> {
        slots.iter().map(|slot| self.slot(*slot)).collect()
    }

    /// Place a call's return values; `ret_slots` are their caller-frame
    /// locations. The call clobbers the whole callee region, so clear all Transfer
    /// bindings, then re-bind each `Transfer` ret (for GC) and copy each `Home` in.
    fn bind_call_returns(&mut self, rets: &[NamedSlot], ret_slots: &[TypedSlot]) -> VMResult<()> {
        self.transfer_bindings.fill(None);
        for (k, ret_slot) in rets.iter().enumerate() {
            match *ret_slot {
                NamedSlot::Transfer(j) => {
                    self.transfer_bindings[j.0 as usize] = Some(ret_slots[k]);
                },
                NamedSlot::Home(i) => {
                    let src = ret_slots[k].slot;
                    let dst = self.ctx.home_slots[i.0 as usize];
                    self.emit_single_move(dst.offset, src)?;
                },
            }
        }
        Ok(())
    }

    /// Requires `transfer_bindings` to match the live Transfer slots at this offset.
    fn begin_step(&mut self) {
        self.step_start = self.out_buf.len();
    }

    /// Call after committing Transfer bindings so the deep copy's safe point
    /// includes any Transfer destination and excludes consumed Transfer values.
    fn emit_staged_deep_copy(&mut self) -> VMResult<()> {
        if let Some(op) = self.staged_deep_copy.take() {
            self.begin_step();
            self.emit(op)?;
        }
        Ok(())
    }

    /// Append `op`, stamped with `current_origin`. The sole emission path,
    /// so origins stay parallel to the code by construction. An allocating
    /// `op` also gets a `SafePointEntry` at its index, with a pointer map
    /// built from the live `transfer_bindings`. An allocating micro-op must
    /// start its step because an earlier micro-op could make those bindings
    /// stale or leave a live heap pointer in an untracked scratch slot.
    fn emit(&mut self, op: MicroOp) -> VMResult<()> {
        if self.staged_deep_copy.is_some() {
            return Err(VMInternalError::new(
                LoweringError::MicroOpEmittedWhileDeepCopyStaged,
            ));
        }
        if op.is_allocating() {
            let code_offset = CodeOffset(self.out_buf.len() as u32);
            if self.out_buf.len() != self.step_start {
                return Err(VMInternalError::new(
                    LoweringError::AllocatingOpNotFirstInStep {
                        code_offset: code_offset.0,
                    },
                ));
            }
            let pointers = self.live_transfer_pointers()?;
            self.pending_safe_points.push(SafePointEntry {
                code_offset,
                layout: FrameLayoutInfo::new(pointers),
            });
        }
        self.out_buf.push(op);
        self.origins_buf.push(self.current_origin);
        Ok(())
    }

    /// Frame-relative pointer map for live Transfer slots. Overlapping live
    /// bindings indicate a lowering error.
    fn live_transfer_pointers(&self) -> VMResult<PointerMap> {
        let mut live = self
            .transfer_bindings
            .iter()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        live.sort_unstable_by_key(|binding| binding.slot.offset.0);
        pointer_map_of_types(
            self.ctx.layouts,
            live.iter()
                .map(|binding| (binding.slot.offset.0, binding.ty)),
        )
    }

    /// Record a fixup for the branch micro-op about to be emitted next, so
    /// `fixup_branches` can resolve its target and gas. Call immediately
    /// before the corresponding `emit`.
    fn record_branch_fixup(&mut self) {
        self.branch_fixups.push(BranchFixup {
            idx: self.out_buf.len(),
            fallthrough_label: None,
        });
    }

    /// Emits the non-allocating copy that boxes a `size`-byte value from the
    /// frame slot `src` into the heap object at.
    fn emit_heap_move_to(
        &mut self,
        heap_ptr: FrameOffset,
        src: FrameOffset,
        size: u32,
    ) -> VMResult<()> {
        if size == 8 {
            self.emit(MicroOp::HeapMoveTo8 {
                heap_ptr,
                offset: 0,
                src,
            })?;
        } else {
            self.emit(MicroOp::HeapMoveTo {
                heap_ptr,
                offset: 0,
                src,
                size,
            })?;
        }
        Ok(())
    }

    /// Emits the non-allocating copy that unboxes a `size`-byte value from the
    /// heap object at into frame slot `dst`.
    fn emit_heap_move_from(
        &mut self,
        dst: FrameOffset,
        heap_ptr: FrameOffset,
        size: u32,
    ) -> VMResult<()> {
        if size == 8 {
            self.emit(MicroOp::HeapMoveFrom8 {
                dst,
                heap_ptr,
                offset: 0,
            })?;
        } else {
            self.emit(MicroOp::HeapMoveFrom {
                dst,
                heap_ptr,
                offset: 0,
                size,
            })?;
        }
        Ok(())
    }

    /// `DescriptorId` published for `vec_ty`, with the shared diagnostic of
    /// the allocating vector ops. `op_name` prefixes the error message.
    fn vector_descriptor_id(
        &self,
        op_name: &'static str,
        vec_ty: InternedType,
    ) -> VMResult<DescriptorId> {
        self.ctx.vec_descriptor_id(vec_ty).ok_or_else(|| {
            VMInternalError::new(LoweringError::VectorTypeNoDescriptor { op: op_name })
        })
    }

    /// Interned-type corresponding to `slot`.
    fn slot_interned_type(&self, slot: NamedSlot) -> VMResult<InternedType> {
        Ok(match slot {
            NamedSlot::Home(i) => self.home_slot_types[i.0 as usize],
            NamedSlot::Transfer(j) => self.transfer_binding(j)?.ty,
        })
    }

    /// Canonical [`Type`] variant of `slot`. Use [`Self::slot_interned_type`]
    /// when an interned pointer is needed instead.
    fn slot_type(&self, slot: NamedSlot) -> VMResult<&'static Type> {
        Ok(view_type(self.slot_interned_type(slot)?))
    }

    /// After a byte copy to `dst_off`, stage a deep copy of any heap objects
    /// owned by the copied value. References remain shallow copies.
    /// Call as the instruction's last lowering action.
    fn stage_deep_copy(&mut self, dst_ty: InternedType, dst_off: FrameOffset) -> VMResult<()> {
        if matches!(
            view_type(dst_ty),
            Type::ImmutRef { .. } | Type::MutRef { .. }
        ) {
            return Ok(());
        }
        let pointers =
            PointerMap::of_type(self.ctx.layouts, dst_ty).map_err(LoweringError::from)?;
        if !pointers.is_empty() {
            if self.staged_deep_copy.is_some() {
                return Err(VMInternalError::new(LoweringError::DeepCopyStagedTwice));
            }
            self.staged_deep_copy = Some(MicroOp::deep_copy_heap_ptrs(dst_off, pointers));
        }
        Ok(())
    }

    /// Emit an `IntCast` to `to` from `src` into `dst`. The source type comes
    /// from `src`'s slot type and the `to` type is supplied by the caller.
    fn lower_cast(&mut self, dst: NamedSlot, src: NamedSlot, to: IntTy) -> VMResult<()> {
        let from =
            IntTy::from_type(self.slot_type(src)?).ok_or(LoweringError::CastSourceNotInteger)?;
        let src_info = self.slot(src)?;
        let dst_info = self.def_slot(dst)?;
        self.emit(MicroOp::IntCast(IntCastOp {
            from,
            to,
            dst: dst_info.offset,
            src: src_info.offset,
        }))
    }

    /// Size in bytes of `ref_slot`'s pointee.
    fn ref_pointee_size(&self, ref_slot: NamedSlot) -> VMResult<u32> {
        super::context::ref_pointee_size(self.ctx.layouts, self.slot_interned_type(ref_slot)?)
    }

    /// Emit one byte-copy from `src` to `dst_offset`. Caller is
    /// responsible for ensuring no other concurrent move clobbers the
    /// source bytes.
    fn emit_single_move(&mut self, dst_offset: FrameOffset, src: SizedSlot) -> VMResult<()> {
        if dst_offset == src.offset {
            return Ok(());
        }
        // `Move8` is sound at any offset alignment (it uses unaligned
        // accesses), so dispatch purely on size.
        if src.size == 8 {
            self.emit(MicroOp::Move8 {
                dst: dst_offset,
                src: src.offset,
            })?;
        } else {
            self.emit(MicroOp::Move {
                dst: dst_offset,
                src: src.offset,
                size: src.size,
            })?;
        }
        Ok(())
    }

    /// Emit a standalone comparison writing a 1-byte boolean to `dst`.
    fn emit_int_cmp(
        &mut self,
        cmp: CmpKind,
        dst: FrameOffset,
        lhs: FrameOffset,
        rhs: IntOperand,
    ) -> VMResult<()> {
        self.emit(MicroOp::IntCmp(IntCmpOp {
            op: cmp,
            dst,
            lhs,
            rhs,
        }))
    }

    /// Emit a fused compare-and-branch to the (encoded) `target`. The caller
    /// is responsible for pushing the branch-fixup index first.
    fn emit_jump_int_cmp(
        &mut self,
        target: CodeOffset,
        cmp: CmpKind,
        lhs: FrameOffset,
        rhs: IntOperand,
    ) -> VMResult<()> {
        self.emit(MicroOp::JumpIntCmp(JumpIntCmpOp {
            target,
            op: cmp,
            lhs,
            rhs,
            gas_taken: 0,
            gas_fallthrough: 0,
        }))
    }

    /// Lower one IR instruction.
    fn lower_instr(&mut self, func_ir: &FunctionIR, instr: &Instr<NamedSlot>) -> VMResult<()> {
        match instr {
            // --- Loads ---
            // TODO(correctness): audit every integer-width use across the
            // specializer and confirm each is the correct width (slot sizes,
            // immediate widths, sign extension).
            Instr::LdImm { dst, imm } => {
                let dst_off = self.def_slot(*dst)?.offset;
                self.emit(store_imm_op(dst_off, imm))?;
            },
            Instr::LdConst { dst, const_idx } => {
                let ty = view_type(self.ctx.module.interned_constant_type_at(*const_idx));
                let bcs_bytes = self.ctx.module.constant_data_at(*const_idx);
                let dst_info = self.def_slot(*dst)?;
                // Constants store their value BCS-encoded. Fixed-width
                // integers encode as their raw little-endian bytes and
                // `address` as its 32 raw bytes, both with no length prefix,
                // so the constant data drops straight into the matching
                // `StoreImm`. Vectors are heap-allocated at runtime from the
                // constant pool, so they keep their own micro-op.
                //
                // TODO(correctness): revisit this when we fix the endianness
                // story for the VM.
                match ty {
                    Type::Bool | Type::U8 | Type::I8 => {
                        self.emit(MicroOp::StoreImm1 {
                            dst: dst_info.offset,
                            imm: const_imm::<1>(*const_idx, bcs_bytes)?[0],
                        })?;
                    },
                    Type::U16 | Type::I16 => {
                        self.emit(MicroOp::StoreImm2 {
                            dst: dst_info.offset,
                            imm: const_imm::<2>(*const_idx, bcs_bytes)?,
                        })?;
                    },
                    Type::U32 | Type::I32 => {
                        self.emit(MicroOp::StoreImm4 {
                            dst: dst_info.offset,
                            imm: const_imm::<4>(*const_idx, bcs_bytes)?,
                        })?;
                    },
                    Type::U64 | Type::I64 => {
                        self.emit(MicroOp::StoreImm8 {
                            dst: dst_info.offset,
                            imm: const_imm::<8>(*const_idx, bcs_bytes)?,
                        })?;
                    },
                    Type::U128 | Type::I128 => {
                        self.emit(MicroOp::StoreImm16 {
                            dst: dst_info.offset,
                            imm: Box::new(const_imm::<16>(*const_idx, bcs_bytes)?),
                        })?;
                    },
                    Type::U256 | Type::I256 | Type::Address => {
                        self.emit(MicroOp::StoreImm32 {
                            dst: dst_info.offset,
                            imm: Box::new(const_imm::<32>(*const_idx, bcs_bytes)?),
                        })?;
                    },
                    Type::Vector { .. } => {
                        self.emit(MicroOp::StoreImmVec {
                            dst: dst_info.offset,
                            idx: *const_idx,
                        })?;
                    },
                    // The bytecode verifier rejects constants of these types,
                    // so reaching them here is an invariant violation.
                    Type::Signer
                    | Type::ImmutRef { .. }
                    | Type::MutRef { .. }
                    | Type::Nominal { .. }
                    | Type::Function { .. }
                    | Type::TypeParam { .. } => {
                        return Err(VMInternalError::new(
                            LoweringError::LdConstTypeNotPermitted { idx: const_idx.0 },
                        ))
                    },
                }
            },

            // --- Copy/Move ---
            // `Move` transfers ownership: a byte copy is the whole operation.
            Instr::Move { dst, src } => {
                let src_info = self.slot(*src)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit_single_move(dst_info.offset, src_info)?;
            },
            // `Copy` must produce an independent value: byte copy, then deep-copy
            // any owned heap pointers so a heap-backed value does not alias.
            Instr::Copy { dst, src } => {
                let src_info = self.slot(*src)?;
                let dst_info = self.def_typed_slot(*dst)?;
                self.emit_single_move(dst_info.slot.offset, src_info)?;
                self.stage_deep_copy(dst_info.ty, dst_info.slot.offset)?;
            },

            // --- Binary ops ---
            Instr::BinaryOp { dst, op, lhs, rhs } => {
                // TODO(cleanup): BinaryOp / BinaryOpImm share most of their shape
                // (operand resolution + per-kind emit); consider factoring
                // out the common skeleton once cast / cmp ops settle.
                let lhs_info = self.slot(*lhs)?;
                let rhs_info = self.slot(*rhs)?;
                let dst_info = self.def_slot(*dst)?;
                let lhs_interned = self.slot_interned_type(*lhs)?;
                let lhs_ty = view_type(lhs_interned);
                let dst = dst_info.offset;
                let lhs = lhs_info.offset;
                let rhs = rhs_info.offset;

                // Fast path: emit a specialized u64 variant when one exists.
                // u64 `Cmp(_)` / `Or` / `And` have no specialized variant
                // and fall through to the unspecialized path.
                let mut handled = false;
                if lhs_ty.is_u64() {
                    let emitted = match op {
                        BinaryOp::Add => Some(MicroOp::AddU64 { dst, lhs, rhs }),
                        BinaryOp::Sub => Some(MicroOp::SubU64 { dst, lhs, rhs }),
                        BinaryOp::Mul => Some(MicroOp::MulU64 { dst, lhs, rhs }),
                        BinaryOp::Div => Some(MicroOp::DivU64 { dst, lhs, rhs }),
                        BinaryOp::Mod => Some(MicroOp::ModU64 { dst, lhs, rhs }),
                        BinaryOp::BitAnd => Some(MicroOp::BitAndU64 { dst, lhs, rhs }),
                        BinaryOp::BitOr => Some(MicroOp::BitOrU64 { dst, lhs, rhs }),
                        BinaryOp::BitXor => Some(MicroOp::BitXorU64 { dst, lhs, rhs }),
                        BinaryOp::Shl => Some(MicroOp::ShlU64 { dst, lhs, rhs }),
                        BinaryOp::Shr => Some(MicroOp::ShrU64 { dst, lhs, rhs }),
                        BinaryOp::Cmp(_) | BinaryOp::Or | BinaryOp::And => None,
                    };
                    if let Some(micro) = emitted {
                        self.emit(micro)?;
                        handled = true;
                    }
                }

                if !handled {
                    match op {
                        BinaryOp::Add
                        | BinaryOp::Sub
                        | BinaryOp::Mul
                        | BinaryOp::Div
                        | BinaryOp::Mod
                        | BinaryOp::BitAnd
                        | BinaryOp::BitOr
                        | BinaryOp::BitXor => {
                            let rhs = int_operand_from_slot(lhs_ty, rhs)?;
                            if matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor)
                                && rhs.is_signed()
                            {
                                return Err(VMInternalError::new(
                                    LoweringError::BitwiseOnSignedValue,
                                ));
                            }
                            let binop = IntBinaryOp { dst, lhs, rhs };
                            self.emit(match op {
                                BinaryOp::Add => MicroOp::IntAdd(binop),
                                BinaryOp::Sub => MicroOp::IntSub(binop),
                                BinaryOp::Mul => MicroOp::IntMul(binop),
                                BinaryOp::Div => MicroOp::IntDiv(binop),
                                BinaryOp::Mod => MicroOp::IntMod(binop),
                                BinaryOp::BitAnd => MicroOp::IntBitAnd(binop),
                                BinaryOp::BitOr => MicroOp::IntBitOr(binop),
                                BinaryOp::BitXor => MicroOp::IntBitXor(binop),
                                BinaryOp::Shl
                                | BinaryOp::Shr
                                | BinaryOp::Cmp(_)
                                | BinaryOp::Or
                                | BinaryOp::And => {
                                    return Err(VMInternalError::new(
                                        LoweringError::UnexpectedOpInArithArm,
                                    ))
                                },
                            })?;
                        },
                        BinaryOp::Shl | BinaryOp::Shr => {
                            let ty = IntTy::from_type(lhs_ty)
                                .filter(|t| !t.is_signed())
                                .ok_or(LoweringError::ShiftRequiresUnsigned)?;
                            let shift_op = IntShiftOp {
                                ty,
                                dst,
                                lhs,
                                rhs: ShiftOperand::SlotU8(rhs),
                            };
                            self.emit(match op {
                                BinaryOp::Shl => MicroOp::IntShl(shift_op),
                                BinaryOp::Shr => MicroOp::IntShr(shift_op),
                                BinaryOp::Add
                                | BinaryOp::Sub
                                | BinaryOp::Mul
                                | BinaryOp::Div
                                | BinaryOp::Mod
                                | BinaryOp::BitAnd
                                | BinaryOp::BitOr
                                | BinaryOp::BitXor
                                | BinaryOp::Cmp(_)
                                | BinaryOp::Or
                                | BinaryOp::And => {
                                    return Err(VMInternalError::new(
                                        LoweringError::UnexpectedOpInShiftArm,
                                    ))
                                },
                            })?;
                        },
                        // Comparison produces a 1-byte boolean.
                        BinaryOp::Cmp(cmp) => match eq_kind(lhs_ty)? {
                            EqKind::Int => {
                                let rhs = cmp_operand_from_slot(lhs_ty, rhs)?;
                                self.emit_int_cmp(*cmp, dst, lhs, rhs)?;
                            },
                            EqKind::NonIntValue => {
                                self.emit(MicroOp::ValueCmp(ValueCmpOp {
                                    negate: eq_negate(*cmp)?,
                                    dst,
                                    lhs,
                                    rhs,
                                    ty: lhs_interned,
                                }))?;
                            },
                            EqKind::Ref => {
                                self.emit(MicroOp::ValueRefCmp(ValueRefCmpOp {
                                    negate: eq_negate(*cmp)?,
                                    dst,
                                    lhs,
                                    rhs,
                                    ty: strip_ref(lhs_interned)
                                        .ok_or(LoweringError::ExpectedReferenceType)?,
                                }))?;
                            },
                        },
                        // Logical and/or on 1-byte booleans.
                        BinaryOp::And => self.emit(MicroOp::BoolAnd { dst, lhs, rhs })?,
                        BinaryOp::Or => self.emit(MicroOp::BoolOr { dst, lhs, rhs })?,
                    }
                }
            },

            // --- Binary ops with immediate ---
            Instr::BinaryOpImm { dst, op, lhs, imm } => {
                // TODO(cleanup): see [`Instr::BinaryOp`] above on factoring out the
                // shared skeleton between the reg-reg and imm forms.
                let lhs_info = self.slot(*lhs)?;
                let dst_info = self.def_slot(*dst)?;
                let lhs_ty = self.slot_type(*lhs)?;
                let dst = dst_info.offset;
                let lhs = lhs_info.offset;

                // Fast path: u64 specialized imm variants where they exist.
                // u64 BitAnd/BitOr/BitXor/Cmp/Or/And imm have no specialized
                // variant and fall through to the unspecialized path below.
                let mut handled = false;
                if lhs_ty.is_u64() {
                    let emitted = match op {
                        BinaryOp::Add => Some(MicroOp::AddU64Imm {
                            dst,
                            src: lhs,
                            imm: imm_to_u64(imm)?,
                        }),
                        BinaryOp::Sub => Some(MicroOp::SubU64Imm {
                            dst,
                            src: lhs,
                            imm: imm_to_u64(imm)?,
                        }),
                        BinaryOp::Mul => Some(MicroOp::MulU64Imm {
                            dst,
                            src: lhs,
                            imm: imm_to_u64(imm)?,
                        }),
                        // Zero divisors and shifts >= 64 must produce VM errors only if executed.
                        // Use checked integer operations, since the corresponding unchecked
                        // u64 immediate operations require valid operands.
                        BinaryOp::Div | BinaryOp::Mod if imm_to_u64(imm)? == 0 => None,
                        BinaryOp::Shl | BinaryOp::Shr if shift_imm_u8(imm)? >= 64 => None,
                        BinaryOp::Div => Some(MicroOp::DivU64Imm {
                            dst,
                            src: lhs,
                            imm: imm_to_u64(imm)?,
                        }),
                        BinaryOp::Mod => Some(MicroOp::ModU64Imm {
                            dst,
                            src: lhs,
                            imm: imm_to_u64(imm)?,
                        }),
                        BinaryOp::Shl => Some(MicroOp::ShlU64Imm {
                            dst,
                            src: lhs,
                            imm: shift_imm_u8(imm)?,
                        }),
                        BinaryOp::Shr => Some(MicroOp::ShrU64Imm {
                            dst,
                            src: lhs,
                            imm: shift_imm_u8(imm)?,
                        }),
                        BinaryOp::BitAnd
                        | BinaryOp::BitOr
                        | BinaryOp::BitXor
                        | BinaryOp::Cmp(_)
                        | BinaryOp::Or
                        | BinaryOp::And => None,
                    };
                    if let Some(micro) = emitted {
                        self.emit(micro)?;
                        handled = true;
                    }
                }

                if !handled {
                    match op {
                        BinaryOp::Add
                        | BinaryOp::Sub
                        | BinaryOp::Mul
                        | BinaryOp::Div
                        | BinaryOp::Mod
                        | BinaryOp::BitAnd
                        | BinaryOp::BitOr
                        | BinaryOp::BitXor => {
                            let rhs = int_operand_from_imm(imm)?;
                            if matches!(op, BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor)
                                && rhs.is_signed()
                            {
                                return Err(VMInternalError::new(
                                    LoweringError::BitwiseOnSignedValue,
                                ));
                            }
                            let binop = IntBinaryOp { dst, lhs, rhs };
                            self.emit(match op {
                                BinaryOp::Add => MicroOp::IntAdd(binop),
                                BinaryOp::Sub => MicroOp::IntSub(binop),
                                BinaryOp::Mul => MicroOp::IntMul(binop),
                                BinaryOp::Div => MicroOp::IntDiv(binop),
                                BinaryOp::Mod => MicroOp::IntMod(binop),
                                BinaryOp::BitAnd => MicroOp::IntBitAnd(binop),
                                BinaryOp::BitOr => MicroOp::IntBitOr(binop),
                                BinaryOp::BitXor => MicroOp::IntBitXor(binop),
                                BinaryOp::Shl
                                | BinaryOp::Shr
                                | BinaryOp::Cmp(_)
                                | BinaryOp::Or
                                | BinaryOp::And => {
                                    return Err(VMInternalError::new(
                                        LoweringError::UnexpectedOpInArithArm,
                                    ))
                                },
                            })?;
                        },
                        BinaryOp::Shl | BinaryOp::Shr => {
                            let ty = IntTy::from_type(lhs_ty)
                                .filter(|t| !t.is_signed())
                                .ok_or(LoweringError::ShiftRequiresUnsigned)?;
                            let shift_op = IntShiftOp {
                                ty,
                                dst,
                                lhs,
                                rhs: ShiftOperand::ImmU8(shift_imm_u8(imm)?),
                            };
                            self.emit(match op {
                                BinaryOp::Shl => MicroOp::IntShl(shift_op),
                                BinaryOp::Shr => MicroOp::IntShr(shift_op),
                                BinaryOp::Add
                                | BinaryOp::Sub
                                | BinaryOp::Mul
                                | BinaryOp::Div
                                | BinaryOp::Mod
                                | BinaryOp::BitAnd
                                | BinaryOp::BitOr
                                | BinaryOp::BitXor
                                | BinaryOp::Cmp(_)
                                | BinaryOp::Or
                                | BinaryOp::And => {
                                    return Err(VMInternalError::new(
                                        LoweringError::UnexpectedOpInShiftArm,
                                    ))
                                },
                            })?;
                        },
                        // Comparison against an immediate producing a 1-byte boolean.
                        BinaryOp::Cmp(cmp) => {
                            let rhs = cmp_operand_from_imm(imm)?;
                            self.emit_int_cmp(*cmp, dst, lhs, rhs)?;
                        },
                        // Logical and/or against a constant bool, with identity
                        // `true` for `&&` and `false` for `||`: the identity
                        // yields `src`, the other value yields the constant `!identity`.
                        BinaryOp::And | BinaryOp::Or => {
                            let ImmValue::Bool(b) = imm else {
                                return Err(VMInternalError::new(LoweringError::ImmMustBeBool));
                            };
                            let identity = matches!(op, BinaryOp::And);
                            if *b == identity {
                                self.emit_single_move(dst, lhs_info)?;
                            } else {
                                self.emit(MicroOp::StoreImm1 {
                                    dst,
                                    imm: (!identity) as u8,
                                })?;
                            }
                        },
                    }
                }
            },

            // --- Unary ops ---
            Instr::UnaryOp { dst, op, src } => match op {
                UnaryOp::Cast(to) => self.lower_cast(*dst, *src, *to)?,
                UnaryOp::Negate => {
                    let src_ty = self.slot_type(*src)?;
                    let signed_ty = IntTy::from_type(src_ty)
                        .filter(|t| t.is_signed())
                        .ok_or(LoweringError::NegateRequiresSignedInt)?;
                    let src_info = self.slot(*src)?;
                    let dst_info = self.def_slot(*dst)?;
                    self.emit(MicroOp::IntNegate(IntNegateOp {
                        ty: signed_ty,
                        dst: dst_info.offset,
                        src: src_info.offset,
                    }))?;
                },
                UnaryOp::FreezeRef => {
                    // Runtime no-op: &mut T and &T share the same 16-byte
                    // fat-pointer representation. Propagate the slot value.
                    // TODO(cleanup): fold this away at the stackless exec IR level so
                    // lowering emits nothing at all.
                    let src_info = self.slot(*src)?;
                    let dst_info = self.def_slot(*dst)?;
                    self.emit_single_move(dst_info.offset, src_info)?;
                },
                UnaryOp::Not => {
                    let src_info = self.slot(*src)?;
                    let dst_info = self.def_slot(*dst)?;
                    self.emit(MicroOp::BoolNot {
                        dst: dst_info.offset,
                        src: src_info.offset,
                    })?;
                },
            },

            // --- References ---
            Instr::ImmBorrowLoc { dst, local } | Instr::MutBorrowLoc { dst, local } => {
                let src_info = self.slot(*local)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit(MicroOp::SlotBorrow {
                    dst: dst_info.offset,
                    local: src_info.offset,
                })?;
            },
            Instr::ReadRef { dst, src } => {
                // TODO(perf): `size` could equivalently come from `dst_info.size`
                // (the loaded value's slot) — IR typing forces it to equal
                // the ref's pointee size. `ref_pointee_size` is the more
                // type-faithful path; `dst_info.size` would be cheaper.
                let size = self.ref_pointee_size(*src)?;
                let ref_info = self.slot(*src)?;
                let dst_info = self.def_typed_slot(*dst)?;
                self.emit(MicroOp::ReadRef {
                    dst: dst_info.slot.offset,
                    ref_ptr: ref_info.offset,
                    size,
                })?;
                self.stage_deep_copy(dst_info.ty, dst_info.slot.offset)?;
            },
            Instr::WriteRef { dst_ref, val } => {
                // TODO(perf): `size` could equivalently come from `src_info.size`
                // (the value being written) — IR typing forces it to equal
                // the ref's pointee size. `ref_pointee_size` is the more
                // type-faithful path; `src_info.size` would be cheaper.
                let size = self.ref_pointee_size(*dst_ref)?;
                let ref_info = self.slot(*dst_ref)?;
                let src_info = self.slot(*val)?;
                self.emit(MicroOp::WriteRef {
                    ref_ptr: ref_info.offset,
                    src: src_info.offset,
                    size,
                })?;
            },

            // --- Control flow ---
            Instr::Branch {
                target: Label(label),
            } => {
                self.record_branch_fixup();
                self.emit(MicroOp::Jump {
                    target: CodeOffset(encode_label(*label)),
                    gas: 0,
                })?;
            },
            Instr::BrTrue {
                target: Label(label),
                cond,
            } => {
                let cond_info = self.slot(*cond)?;
                self.record_branch_fixup();
                self.emit(MicroOp::JumpNotZeroByte {
                    target: CodeOffset(encode_label(*label)),
                    src: cond_info.offset,
                    gas_taken: 0,
                    gas_fallthrough: 0,
                })?;
            },
            Instr::BrFalse {
                target: Label(label),
                cond,
            } => {
                let cond_info = self.slot(*cond)?;
                self.record_branch_fixup();
                self.emit(MicroOp::JumpZeroByte {
                    target: CodeOffset(encode_label(*label)),
                    src: cond_info.offset,
                    gas_taken: 0,
                    gas_fallthrough: 0,
                })?;
            },

            // --- Fused compare+branch ---
            Instr::BrCmp {
                target: Label(label),
                op,
                lhs,
                rhs,
            } => {
                let lhs_interned = self.slot_interned_type(*lhs)?;
                let lhs_ty = view_type(lhs_interned);
                let lhs_info = self.slot(*lhs)?;
                let lhs_off = lhs_info.offset;
                let rhs_off = self.slot(*rhs)?.offset;
                let target = CodeOffset(encode_label(*label));
                self.record_branch_fixup();
                // Fast path: unsigned `u64` ordering / not-equal use the
                // specialized jumps. Everything else goes through the general
                // `JumpIntCmp`, which dispatches on the operand type.
                match (lhs_ty.is_u64(), op) {
                    (true, CmpKind::Lt) => self.emit(MicroOp::JumpLessU64 {
                        target,
                        lhs: lhs_off,
                        rhs: rhs_off,
                        gas_taken: 0,
                        gas_fallthrough: 0,
                    })?,
                    (true, CmpKind::Ge) => self.emit(MicroOp::JumpGreaterEqualU64 {
                        target,
                        lhs: lhs_off,
                        rhs: rhs_off,
                        gas_taken: 0,
                        gas_fallthrough: 0,
                    })?,
                    // x > y ↔ y < x
                    (true, CmpKind::Gt) => self.emit(MicroOp::JumpLessU64 {
                        target,
                        lhs: rhs_off,
                        rhs: lhs_off,
                        gas_taken: 0,
                        gas_fallthrough: 0,
                    })?,
                    // x <= y ↔ y >= x
                    (true, CmpKind::Le) => self.emit(MicroOp::JumpGreaterEqualU64 {
                        target,
                        lhs: rhs_off,
                        rhs: lhs_off,
                        gas_taken: 0,
                        gas_fallthrough: 0,
                    })?,
                    (true, CmpKind::Neq) => self.emit(MicroOp::JumpNotEqualU64 {
                        target,
                        lhs: lhs_off,
                        rhs: rhs_off,
                        gas_taken: 0,
                        gas_fallthrough: 0,
                    })?,
                    _ => match eq_kind(lhs_ty)? {
                        EqKind::Int => {
                            let rhs_op = cmp_operand_from_slot(lhs_ty, rhs_off)?;
                            self.emit_jump_int_cmp(target, *op, lhs_off, rhs_op)?;
                        },
                        EqKind::NonIntValue => {
                            self.emit(MicroOp::JumpValueCmp(JumpValueCmpOp {
                                target,
                                negate: eq_negate(*op)?,
                                lhs: lhs_off,
                                rhs: rhs_off,
                                ty: lhs_interned,
                                gas_taken: 0,
                                gas_fallthrough: 0,
                            }))?;
                        },
                        EqKind::Ref => {
                            self.emit(MicroOp::JumpValueRefCmp(JumpValueRefCmpOp {
                                target,
                                negate: eq_negate(*op)?,
                                lhs: lhs_off,
                                rhs: rhs_off,
                                ty: strip_ref(lhs_interned)
                                    .ok_or(LoweringError::ExpectedReferenceType)?,
                                gas_taken: 0,
                                gas_fallthrough: 0,
                            }))?;
                        },
                    },
                }
            },
            Instr::BrCmpImm {
                target: Label(label),
                op,
                lhs,
                imm,
            } => {
                let lhs_ty = self.slot_type(*lhs)?;
                let lhs_off = self.slot(*lhs)?.offset;
                let target = CodeOffset(encode_label(*label));
                self.record_branch_fixup();
                if lhs_ty.is_u64() {
                    // Fast path: specialized unsigned `u64` ordering jumps.
                    // Note: equality has no specialized imm jump, so it uses
                    // the general `JumpIntCmp`.
                    let v = imm_to_u64(imm)?;
                    match op {
                        CmpKind::Ge => self.emit(MicroOp::JumpGreaterEqualU64Imm {
                            target,
                            src: lhs_off,
                            imm: v,
                            gas_taken: 0,
                            gas_fallthrough: 0,
                        })?,
                        CmpKind::Lt => self.emit(MicroOp::JumpLessU64Imm {
                            target,
                            src: lhs_off,
                            imm: v,
                            gas_taken: 0,
                            gas_fallthrough: 0,
                        })?,
                        CmpKind::Gt => self.emit(MicroOp::JumpGreaterU64Imm {
                            target,
                            src: lhs_off,
                            imm: v,
                            gas_taken: 0,
                            gas_fallthrough: 0,
                        })?,
                        CmpKind::Le => self.emit(MicroOp::JumpLessEqualU64Imm {
                            target,
                            src: lhs_off,
                            imm: v,
                            gas_taken: 0,
                            gas_fallthrough: 0,
                        })?,
                        CmpKind::Eq | CmpKind::Neq => {
                            self.emit_jump_int_cmp(target, *op, lhs_off, IntOperand::ImmU64(v))?
                        },
                    }
                } else {
                    let rhs_op = cmp_operand_from_imm(imm)?;
                    self.emit_jump_int_cmp(target, *op, lhs_off, rhs_op)?;
                }
            },

            // --- Calls ---
            Instr::Call { data } => {
                self.lower_call(func_ir, &data.args, &data.rets, data.reentrancy_check)?;
            },

            // --- Return ---
            Instr::Ret { srcs } => {
                // Return destinations overlap home slots, so returning `(b, a)`
                // from parameters `(a, b)` can require a swap. Parallel copies
                // preserve unread sources, using scratch to break cycles.
                let mut copies = Vec::with_capacity(srcs.len());
                for (ret_idx, slot) in srcs.iter().enumerate() {
                    let src = self.slot(*slot)?;
                    let dst = self.ctx.return_slots[ret_idx];
                    copies.push(parallel_copy::Copy {
                        src: src.offset,
                        dst: dst.offset,
                        width: src.size,
                    });
                }
                let mut copy_ops = Vec::new();
                let scratch_used =
                    parallel_copy::emit_parallel_copy(&mut copy_ops, &copies, self.ctx.scratch)?;
                self.scratch_size = self.scratch_size.max(scratch_used);
                // Scratch is not GC-tracked, so no GC may run while it holds values.
                debug_assert!(
                    !copy_ops.iter().any(MicroOp::is_allocating),
                    "Ret copies must not allocate while scratch is live"
                );
                for copy_op in copy_ops {
                    self.emit(copy_op)?;
                }
                self.emit(MicroOp::Return)?;
            },

            // --- Abort ---
            Instr::Abort { code } => {
                let code = self.slot(*code)?;
                self.emit(MicroOp::Abort { code: code.offset })?;
            },
            Instr::AbortMsg { code, msg } => {
                let code = self.slot(*code)?;
                let message = self.slot(*msg)?;
                self.emit(MicroOp::AbortMsg {
                    code: code.offset,
                    message: message.offset,
                })?;
            },

            // --- Vector ---
            Instr::VecLen { dst, vec_ref, .. } => {
                let vec_ref_info = self.slot(*vec_ref)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit(MicroOp::VecLen {
                    dst: dst_info.offset,
                    vec_ref: vec_ref_info.offset,
                })?;
            },
            Instr::VecImmBorrow {
                dst,
                elem_ty,
                vec_ref,
                idx,
            }
            | Instr::VecMutBorrow {
                dst,
                elem_ty,
                vec_ref,
                idx,
            } => {
                let elem_size = concrete_type_size(
                    self.ctx.layouts,
                    self.concrete_ty(*elem_ty)?,
                    "vector elem type",
                )?;
                let vec_ref_info = self.slot(*vec_ref)?;
                let idx_info = self.slot(*idx)?;
                let dst_info = self.def_slot(*dst)?;
                // The fat pointer does not distinguish between mutable and immutable borrow.
                self.emit(MicroOp::VecBorrow {
                    dst: dst_info.offset,
                    vec_ref: vec_ref_info.offset,
                    idx: idx_info.offset,
                    elem_size,
                })?;
            },
            Instr::VecPopBack {
                dst,
                elem_ty,
                vec_ref,
            } => {
                let elem_size = concrete_type_size(
                    self.ctx.layouts,
                    self.concrete_ty(*elem_ty)?,
                    "vector elem type",
                )?;
                let vec_ref_info = self.slot(*vec_ref)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit(MicroOp::VecPopBack {
                    dst: dst_info.offset,
                    vec_ref: vec_ref_info.offset,
                    elem_size,
                })?;
            },
            Instr::VecPack {
                dst,
                elem_ty,
                srcs: elems,
            } => {
                let dst_typed = self.def_typed_slot(*dst)?;
                // Empty literal keeps the fast path: null pointer is the empty
                // vector — no allocation, no descriptor needed.
                if elems.is_empty() {
                    self.emit(MicroOp::VecNew {
                        dst: dst_typed.slot.offset,
                    })?;
                } else {
                    let elem_size = concrete_type_size(
                        self.ctx.layouts,
                        self.concrete_ty(*elem_ty)?,
                        "vector elem type",
                    )?;
                    let descriptor_id = self.vector_descriptor_id("VecPack", dst_typed.ty)?;
                    let srcs = elems
                        .iter()
                        .map(|elem| Ok(self.slot(*elem)?.offset))
                        .collect::<VMResult<Vec<_>>>()?;
                    self.emit(MicroOp::VecPack(Box::new(VecPackOp {
                        dst: dst_typed.slot.offset,
                        descriptor_id,
                        elem_size,
                        srcs,
                    })))?;
                }
            },
            Instr::VecUnpack { dsts, elem_ty, src } => {
                // TODO(completeness): the Move compiler only emits `VecUnpack` with count 0,
                // but handwritten bytecode may use it with any count. If we
                // restrict to count 0, we can apply simplifications.
                let elem_size = concrete_type_size(
                    self.ctx.layouts,
                    self.concrete_ty(*elem_ty)?,
                    "vector elem type",
                )?;
                let src_info = self.slot(*src)?;
                let dst_offsets = dsts
                    .iter()
                    .map(|dst| Ok(self.def_slot(*dst)?.offset))
                    .collect::<VMResult<Vec<_>>>()?;
                self.emit(MicroOp::VecUnpack(Box::new(VecUnpackOp {
                    src: src_info.offset,
                    elem_size,
                    dsts: dst_offsets,
                })))?;
            },
            Instr::VecSwap {
                vec_ref,
                elem_ty,
                idx_a,
                idx_b,
            } => {
                let elem_size = concrete_type_size(
                    self.ctx.layouts,
                    self.concrete_ty(*elem_ty)?,
                    "vector elem type",
                )?;
                let vec_ref_info = self.slot(*vec_ref)?;
                let idx_a_info = self.slot(*idx_a)?;
                let idx_b_info = self.slot(*idx_b)?;
                self.emit(MicroOp::VecSwap {
                    vec_ref: vec_ref_info.offset,
                    idx_a: idx_a_info.offset,
                    idx_b: idx_b_info.offset,
                    elem_size,
                })?;
            },
            Instr::VecPushBack {
                vec_ref,
                elem_ty,
                val,
            } => {
                let elem_size = concrete_type_size(
                    self.ctx.layouts,
                    self.concrete_ty(*elem_ty)?,
                    "vector elem type",
                )?;
                let vec_ty = strip_ref(self.slot_interned_type(*vec_ref)?)
                    .ok_or(LoweringError::ExpectedReferenceType)?;
                let descriptor_id = self.vector_descriptor_id("VecPushBack", vec_ty)?;
                let vec_ref_info = self.slot(*vec_ref)?;
                let val_info = self.slot(*val)?;
                self.emit(MicroOp::VecPushBack {
                    vec_ref: vec_ref_info.offset,
                    elem: val_info.offset,
                    elem_size,
                    descriptor_id,
                })?;
            },

            // --- Inline-struct: by-value ---
            //
            // The struct lives in a frame slot at compile-time-known offset;
            // the field's absolute frame offset is therefore also compile-time.
            // No fat pointer is materialized.
            Instr::ImmBorrowLocField {
                dst,
                owner_ty,
                field,
                local,
            }
            | Instr::MutBorrowLocField {
                dst,
                owner_ty,
                field,
                local,
            } => {
                let (field_offset, _) = self.resolve_field(self.concrete_ty(*owner_ty)?, *field)?;
                self.lower_local_field_borrow(field_offset, *local, *dst)?;
            },
            Instr::ReadLocField {
                dst,
                owner_ty,
                field,
                local,
            } => {
                let field = self.resolve_field(self.concrete_ty(*owner_ty)?, *field)?;
                self.lower_local_field_read(field, *local, *dst)?;
            },
            Instr::WriteLocField {
                local,
                owner_ty,
                field,
                val,
            } => {
                let field = self.resolve_field(self.concrete_ty(*owner_ty)?, *field)?;
                self.lower_local_field_write(field, *local, *val)?;
            },

            // --- Inline-struct: by-ref ---
            //
            // The struct's location is only known at runtime via the fat
            // pointer in `src` (or `dst_ref`). Use the offset-bearing ref
            // micro-ops to fold the field offset into the address compute in a
            // single dispatch.
            Instr::ImmBorrowField {
                dst,
                owner_ty,
                field,
                src,
            }
            | Instr::MutBorrowField {
                dst,
                owner_ty,
                field,
                src,
            } => {
                let (field_offset, _) = self.resolve_field(self.concrete_ty(*owner_ty)?, *field)?;
                self.lower_ref_field_borrow(field_offset, *src, *dst)?;
            },
            Instr::ReadField {
                dst,
                owner_ty,
                field,
                src,
            } => {
                let field = self.resolve_field(self.concrete_ty(*owner_ty)?, *field)?;
                self.lower_ref_field_read(field, *src, *dst)?;
            },
            Instr::WriteField {
                dst_ref,
                owner_ty,
                field,
                val,
            } => {
                let field = self.resolve_field(self.concrete_ty(*owner_ty)?, *field)?;
                self.lower_ref_field_write(field, *dst_ref, *val)?;
            },

            // --- Fused inline-struct field CHAINS ---
            //
            // The whole run reaches one field at `base(root) + Σ offsets`, so
            // each lowers to exactly one micro-op (the same one the single-field
            // op uses), with the summed offset and terminal size folded in.
            Instr::ReadLocFieldChain { dst, path, local } => {
                let field = self.resolve_field_path(path)?;
                self.lower_local_field_read(field, *local, *dst)?;
            },
            Instr::WriteLocFieldChain { local, path, val } => {
                let field = self.resolve_field_path(path)?;
                self.lower_local_field_write(field, *local, *val)?;
            },
            Instr::ImmBorrowLocFieldChain { dst, path, local }
            | Instr::MutBorrowLocFieldChain { dst, path, local } => {
                let (field_offset, _) = self.resolve_field_path(path)?;
                self.lower_local_field_borrow(field_offset, *local, *dst)?;
            },
            Instr::ReadFieldChain { dst, path, src } => {
                let field = self.resolve_field_path(path)?;
                self.lower_ref_field_read(field, *src, *dst)?;
            },
            Instr::WriteFieldChain { dst_ref, path, val } => {
                let field = self.resolve_field_path(path)?;
                self.lower_ref_field_write(field, *dst_ref, *val)?;
            },
            Instr::ImmBorrowFieldChain { dst, path, src }
            | Instr::MutBorrowFieldChain { dst, path, src } => {
                let (field_offset, _) = self.resolve_field_path(path)?;
                self.lower_ref_field_borrow(field_offset, *src, *dst)?;
            },

            // --- Pack / Unpack: per-field byte copies between frame slots ---
            //
            // Per instance, emit fields in whichever order is overlap-safe
            // for the resolved offsets: reverse if `reverse_emit_is_safe`,
            // else forward if `forward_emit_is_safe`, else bail. A true
            // copy cycle (which neither order resolves) needs a swap-style
            // bytecode op which does not currently exist.
            Instr::Pack {
                dst,
                struct_ty,
                srcs,
            } => {
                // After substitution, `struct_ty` must be a concrete nominal
                // with a populated layout.
                let struct_ty = self.concrete_ty(*struct_ty)?;
                // (offset, size, align) per field.
                let field_layouts = self.struct_field_layouts(struct_ty, "Pack")?;
                if field_layouts.len() != srcs.len() {
                    return Err(VMInternalError::new(LoweringError::FieldCountMismatch {
                        op: "Pack",
                        provided: srcs.len(),
                        expected: field_layouts.len(),
                    }));
                }
                let dst_info = self.def_slot(*dst)?;
                let arg_infos = srcs
                    .iter()
                    .map(|s| self.slot(*s))
                    .collect::<VMResult<Vec<_>>>()?;
                let copies: Vec<_> = field_layouts
                    .iter()
                    .zip(arg_infos.iter())
                    .map(|(&(offset, size, _align), arg_info)| parallel_copy::Copy {
                        src: arg_info.offset,
                        dst: FrameOffset(dst_info.offset.0 + offset),
                        width: size,
                    })
                    .collect();
                let mut indices: Vec<usize> = (0..field_layouts.len()).collect();
                // TODO(perf): check if we can have cheaper checks for reverse/forward emit safety
                // in the presence of alignments.
                if parallel_copy::reverse_emit_is_safe(&copies) {
                    indices.reverse();
                } else if !parallel_copy::forward_emit_is_safe(&copies) {
                    return Err(VMInternalError::new(LoweringError::NotOverlapSafe {
                        op: "Pack",
                    }));
                }
                for i in indices {
                    let (offset, size, align) = field_layouts[i];
                    self.emit_single_move(FrameOffset(dst_info.offset.0 + offset), SizedSlot {
                        offset: arg_infos[i].offset,
                        size,
                        align,
                    })?;
                }
            },
            Instr::Unpack {
                dsts,
                struct_ty,
                src,
            } => {
                // See the `Instr::Pack` arm above for the `struct_ty` contract.
                let struct_ty = self.concrete_ty(*struct_ty)?;
                let field_layouts = self.struct_field_layouts(struct_ty, "Unpack")?;
                if field_layouts.len() != dsts.len() {
                    return Err(VMInternalError::new(LoweringError::FieldCountMismatch {
                        op: "Unpack",
                        provided: dsts.len(),
                        expected: field_layouts.len(),
                    }));
                }
                let src_info = self.slot(*src)?;
                // Resolve all dst offsets first so the overlap-safety check can
                // run before any load is emitted.
                let mut dst_offsets = Vec::with_capacity(dsts.len());
                for &dst in dsts.iter() {
                    dst_offsets.push(self.def_slot(dst)?.offset);
                }
                let copies: Vec<_> = field_layouts
                    .iter()
                    .zip(dst_offsets.iter())
                    .map(|(&(offset, size, _align), dst_off)| parallel_copy::Copy {
                        src: FrameOffset(src_info.offset.0 + offset),
                        dst: *dst_off,
                        width: size,
                    })
                    .collect();
                let mut indices: Vec<usize> = (0..field_layouts.len()).collect();
                if parallel_copy::reverse_emit_is_safe(&copies) {
                    indices.reverse();
                } else if !parallel_copy::forward_emit_is_safe(&copies) {
                    return Err(VMInternalError::new(LoweringError::NotOverlapSafe {
                        op: "Unpack",
                    }));
                }
                for i in indices {
                    let (offset, size, align) = field_layouts[i];
                    self.emit_single_move(dst_offsets[i], SizedSlot {
                        offset: FrameOffset(src_info.offset.0 + offset),
                        size,
                        align,
                    })?;
                }
            },

            // --- Closures ---
            Instr::PackClosure { data } => {
                // Target identity (with composed type arguments for the
                // generic form) + captured-data descriptor were resolved in
                // `try_build_context`; read them positionally.
                let info = &self.ctx.closure_pack_sites[self.closure_pack_cursor];
                self.closure_pack_cursor += 1;
                let dst_off = self.def_slot(data.dst)?.offset;
                // Captured sources, in ascending captured-param order (the
                // destacker already ordered the IR `captured` list this way).
                let captured_slots = self.slots_to_sized_slots(&data.captured)?;
                self.emit(MicroOp::PackClosure(Box::new(PackClosureOp {
                    dst: dst_off,
                    func_ref: ClosureFuncRef::Unresolved(info.func_ref),
                    mask: data.mask.bits(),
                    persistent: info.persistent,
                    captured_data_descriptor_id: info.captured_data_descriptor_id,
                    values_size: info.values_size,
                    captured_layout_id: info.captured_layout_id,
                    captured: captured_slots,
                })))?;
            },
            Instr::CallClosure { data } => {
                let ret_slots = &self.ctx.closure_call_sites[self.closure_call_cursor];
                self.closure_call_cursor += 1;
                let (closure_slot, provided) = data.closure_and_provided();
                let closure_src = self.slot(closure_slot)?.offset;
                let provided_args = self.slots_to_sized_slots(provided)?;
                self.emit(MicroOp::CallClosure(Box::new(CallClosureOp {
                    closure_src,
                    closure_ty: self.concrete_ty(data.closure_ty)?,
                    provided_args,
                })))?;
                self.bind_call_returns(&data.rets, ret_slots)?;
            },

            // --- Global storage ---
            Instr::Exists {
                dst,
                resource_ty,
                addr,
            } => {
                let concrete_ty = self.concrete_ty(*resource_ty)?;
                let addr_info = self.slot(*addr)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit(MicroOp::Exists {
                    addr: addr_info.offset,
                    ty: concrete_ty,
                    dst: dst_info.offset,
                })?;
            },
            Instr::ImmBorrowGlobal {
                dst,
                resource_ty,
                addr,
            } => {
                let concrete_ty = self.concrete_ty(*resource_ty)?;
                let addr_info = self.slot(*addr)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit(MicroOp::BorrowGlobal {
                    dst: dst_info.offset,
                    addr: addr_info.offset,
                    ty: concrete_ty,
                })?;
            },
            Instr::MutBorrowGlobal {
                dst,
                resource_ty,
                addr,
            } => {
                let concrete_ty = self.concrete_ty(*resource_ty)?;
                let addr_info = self.slot(*addr)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit(MicroOp::BorrowGlobalMut {
                    dst: dst_info.offset,
                    addr: addr_info.offset,
                    ty: concrete_ty,
                })?;
            },
            Instr::MoveFrom {
                dst,
                resource_ty,
                addr,
            } => {
                // Move the resource out as an 8-byte heap pointer into
                // `box_ptr`, then unbox its inline value into `dst`. `MoveFrom`
                // may GC (deep-copy) before it writes `box_ptr`; the unbox copy
                // that follows does not allocate.
                let concrete_ty = self.concrete_ty(*resource_ty)?;
                let box_ptr = self
                    .ctx
                    .resource_box_slot
                    .ok_or(LoweringError::BoxPtrSlotNotReserved { op: "MoveFrom" })?;
                let addr_info = self.slot(*addr)?;
                let dst_info = self.def_slot(*dst)?;
                self.emit(MicroOp::MoveFrom {
                    dst: box_ptr,
                    addr: addr_info.offset,
                    ty: concrete_ty,
                })?;
                debug_assert_eq!(
                    dst_info.size,
                    concrete_type_size(self.ctx.layouts, concrete_ty, "move_from resource")?,
                    "move_from: dst slot width must equal the resource's heap-object payload size",
                );
                self.emit_heap_move_from(dst_info.offset, box_ptr, dst_info.size)?;
            },
            Instr::MoveTo {
                resource_ty,
                signer,
                val,
            } => {
                // Box the inline resource value into a fresh heap object, then
                // publish the pointer. `HeapNew` allocates (and may GC) before
                // it writes `box_ptr`; the `HeapMoveTo` box copy and `MoveTo`
                // that follow do not allocate.
                //
                // If the resource embeds a child heap pointer (e.g. a vector
                // field), the GC inside `HeapNew` relocates it in place before
                // the `HeapMoveTo` reads it: `val` is a home slot, so
                // `derive_frame_layout` lists its pointer offsets in the
                // function's `frame_layout`, which the runtime scans at every
                // collection (not only at frame entry). So `HeapMoveTo` copies
                // the relocated child pointer, not a stale one. This relies on
                // `frame_layout` being a whole-function root set; it would break
                // if safe points became per-PC / liveness-based.
                let concrete_ty = self.concrete_ty(*resource_ty)?;
                let descriptor_id = self
                    .ctx
                    .struct_descriptor_id(concrete_ty)
                    .ok_or(LoweringError::ResourceTypeNoDescriptor { op: "MoveTo" })?;
                let box_ptr = self
                    .ctx
                    .resource_box_slot
                    .ok_or(LoweringError::BoxPtrSlotNotReserved { op: "MoveTo" })?;
                let signer_info = self.slot(*signer)?;
                let val_info = self.slot(*val)?;
                self.emit(MicroOp::HeapNew {
                    dst: box_ptr,
                    descriptor_id,
                })?;
                debug_assert_eq!(
                    val_info.size,
                    concrete_type_size(self.ctx.layouts, concrete_ty, "move_to resource")?,
                    "move_to: val slot width must equal the descriptor payload size HeapNew allocated",
                );
                self.emit_heap_move_to(box_ptr, val_info.offset, val_info.size)?;
                self.emit(MicroOp::MoveTo {
                    signer_ref: signer_info.offset,
                    ty: concrete_ty,
                    src: box_ptr,
                })?;
            },

            // --- Enum variant ops (non-generic) ---
            //
            // Enums are heap objects: `[tag(8)] [variant data]`. Pack
            // allocates, writes the tag, then stores each field; Unpack
            // asserts the runtime tag, then reads each field by value; the
            // others read/write/borrow through the heap pointer. Field offsets
            // come from the derived `EnumLayout`; the `enum_*` helpers add
            // `ENUM_DATA_OFFSET`.
            Instr::PackVariant {
                dst,
                enum_ty,
                variant,
                srcs,
            } => {
                let enum_ty = self.concrete_ty(*enum_ty)?;
                let ctx = self.ctx;
                let layout = ctx
                    .enum_layout(enum_ty)
                    .ok_or(LoweringError::EnumLayoutNotDerived { op: "PackVariant" })?;
                let variant_fields = layout.variants.get(*variant as usize).ok_or(
                    LoweringError::VariantOrdinalOutOfRange {
                        op: "PackVariant",
                        ordinal: *variant as usize,
                    },
                )?;
                if variant_fields.len() != srcs.len() {
                    return Err(VMInternalError::new(LoweringError::FieldCountMismatch {
                        op: "PackVariant",
                        provided: srcs.len(),
                        expected: variant_fields.len(),
                    }));
                }
                let descriptor_id = layout.descriptor_id;
                // GC-safe ordering: `def_slot` only stages the dst's Transfer bind,
                // so the dst is not a safe-point root at the allocating
                // `EnumNew`; the live field args are. `EnumNew` fuses the
                // allocation and the tag store.
                let dst_off = self.def_slot(*dst)?.offset;
                // Resolve the field arg slots up front so we can detect aliasing
                // before emitting.
                let arg_slots = self.slots_to_sized_slots(srcs)?;
                // `EnumNew` writes the heap pointer to its target slot BEFORE the
                // field stores read the args. The slot allocator may thread the
                // enum dst and a field arg through one Transfer position (its
                // read-before-write contract assumes an instruction reads all
                // sources before writing dst), so if `dst`'s pointer slot aliases
                // any arg slot, writing the pointer to `dst` would clobber that
                // arg before its store reads it. In that case stage the pointer in
                // the reserved scratch and publish it to `dst` only after the last
                // store; otherwise write straight to `dst`.
                let aliases_arg =
                    variant_fields
                        .iter()
                        .zip(arg_slots.iter())
                        .any(|(field, arg)| {
                            ranges_overlap(dst_off.0, ENUM_PTR_SIZE, arg.offset.0, field.size)
                        });
                let pack_ptr = if aliases_arg {
                    self.ctx
                        .enum_ptr_scratch
                        .ok_or(LoweringError::EnumPtrScratchMissing { op: "PackVariant" })?
                } else {
                    dst_off
                };
                self.emit(MicroOp::enum_new(pack_ptr, descriptor_id, *variant))?;
                // `enum_store` is non-allocating: no safe point between `EnumNew`
                // and the final store, so the scratch pointer never spans a GC.
                for (field, arg) in variant_fields.iter().zip(arg_slots.iter()) {
                    let size = field.size;
                    let store = if size == 8 {
                        MicroOp::enum_store8(pack_ptr, field.offset, arg.offset)
                    } else {
                        MicroOp::enum_store(pack_ptr, field.offset, arg.offset, size)
                    };
                    self.emit(store)?;
                }
                if aliases_arg {
                    self.emit(MicroOp::Move8 {
                        dst: dst_off,
                        src: pack_ptr,
                    })?;
                }
            },
            Instr::UnpackVariant {
                dsts,
                enum_ty,
                variant,
                src,
            } => {
                let enum_ty = self.concrete_ty(*enum_ty)?;
                let ctx = self.ctx;
                let layout =
                    ctx.enum_layout(enum_ty)
                        .ok_or(LoweringError::EnumLayoutNotDerived {
                            op: "UnpackVariant",
                        })?;
                let variant_fields = layout.variants.get(*variant as usize).ok_or(
                    LoweringError::VariantOrdinalOutOfRange {
                        op: "UnpackVariant",
                        ordinal: *variant as usize,
                    },
                )?;
                if variant_fields.len() != dsts.len() {
                    return Err(VMInternalError::new(LoweringError::FieldCountMismatch {
                        op: "UnpackVariant",
                        provided: dsts.len(),
                        expected: variant_fields.len(),
                    }));
                }
                let src_off = self.slot(*src)?.offset;
                // Resolve all dst slots up front (mirrors struct `Unpack`) so we
                // can detect aliasing before emitting any load.
                let mut dst_offs = Vec::with_capacity(dsts.len());
                for dst in dsts.iter() {
                    dst_offs.push(self.def_slot(*dst)?.offset);
                }
                // Each field load rereads the enum pointer from its source slot.
                // The slot allocator may thread the consumed enum and a field
                // output through one Transfer position (its read-before-write contract
                // assumes sources are read before dsts are written), so if a dst
                // slot aliases `src`, the load that writes that dst corrupts the
                // pointer and the next load dereferences garbage (memory-unsafe).
                // In that case copy the pointer into the reserved scratch and load
                // every field from there; otherwise read straight from `src`.
                let aliases_dst =
                    variant_fields
                        .iter()
                        .zip(dst_offs.iter())
                        .any(|(field, dst_off)| {
                            ranges_overlap(src_off.0, ENUM_PTR_SIZE, dst_off.0, field.size)
                        });
                let load_ptr = if aliases_dst {
                    let scratch =
                        self.ctx
                            .enum_ptr_scratch
                            .ok_or(LoweringError::EnumPtrScratchMissing {
                                op: "UnpackVariant",
                            })?;
                    self.emit(MicroOp::Move8 {
                        dst: scratch,
                        src: src_off,
                    })?;
                    scratch
                } else {
                    src_off
                };
                // Assert the runtime tag matches before reading fields by
                // value. Reachable from a refutable `let E::V { .. } = e` or
                // hand-crafted bytecode; without it, mono-move would read
                // another variant's bytes (potential type confusion).
                //
                // TODO(perf): skip this check when the variant is already
                // known. The common case is a `match` arm, which tests through
                // a reference and then unpacks the value:
                //
                //   r := &L;  if test_variant(r, V) { unpack_variant(L, V) }
                //
                // A forward dataflow in the destack phase could track the fact
                // "local L holds variant V":
                // - Establish it on the true edge of a test of V through a
                //   reference to L. The reference may be kept in a local and
                //   tested in a later block, so track what each reference local
                //   points to.
                // - Invalidate it when L is redefined or mutably borrowed
                //   (`mut_local_borrow_target`): a write through the borrow can
                //   change the variant. This includes a mutable borrow taken
                //   between `r := &L` and the test (allowed while `r` is live).
                // - At a join, keep it only if it holds on every incoming edge.
                // Skip the check only when `src` is a direct move or copy of
                // such a local; otherwise keep it, so an imprecise analysis
                // never drops a needed check.
                self.emit(MicroOp::enum_check_variant(load_ptr, *variant as u64))?;
                for (field, &dst_off) in variant_fields.iter().zip(dst_offs.iter()) {
                    let size = field.size;
                    let load = if size == 8 {
                        MicroOp::enum_load8(load_ptr, field.offset, dst_off)
                    } else {
                        MicroOp::enum_load(load_ptr, field.offset, dst_off, size)
                    };
                    self.emit(load)?;
                }
            },
            Instr::TestVariant {
                dst, variant, src, ..
            } => {
                // `src` is an enum reference.
                let enum_ref = self.slot(*src)?.offset;
                let dst_off = self.def_slot(*dst)?.offset;
                self.emit(MicroOp::enum_test_tag(enum_ref, *variant as u64, dst_off))?;
            },
            // By-reference field read/write: `src`/`dst_ref` is an enum fat
            // pointer. The uniform-offset fast path fuses the heap deref and the
            // value copy into one `Enum{Read,Write}VariantField`; the divergent
            // path fuses the tag dispatch and the copy into one
            // `Enum{Read,Write}VariantFieldByTag`. Both are non-allocating.
            Instr::ReadVariantField {
                dst,
                owner_ty,
                field,
                src,
            } => {
                let access = self.resolve_variant_field(self.concrete_ty(*owner_ty)?, *field)?;
                let src_off = self.slot(*src)?.offset;
                let dst_typed = self.def_typed_slot(*dst)?;
                let dst_off = dst_typed.slot.offset;
                match access.uniform_offset {
                    Some(offset) => self.emit(MicroOp::enum_read_variant_field(
                        src_off,
                        offset,
                        dst_off,
                        access.field_size,
                    ))?,
                    None => self.emit(MicroOp::enum_read_variant_field_by_tag(
                        src_off,
                        &access.offsets,
                        dst_off,
                        access.field_size,
                    ))?,
                }
                // A by-value variant-field read materializes the field; if it is
                // itself heap-backed, make it independent.
                self.stage_deep_copy(dst_typed.ty, dst_off)?;
            },
            Instr::WriteVariantField {
                dst_ref,
                owner_ty,
                field,
                val,
            } => {
                let access = self.resolve_variant_field(self.concrete_ty(*owner_ty)?, *field)?;
                let ref_off = self.slot(*dst_ref)?.offset;
                let val_off = self.slot(*val)?.offset;
                match access.uniform_offset {
                    Some(offset) => self.emit(MicroOp::enum_write_variant_field(
                        ref_off,
                        offset,
                        val_off,
                        access.field_size,
                    ))?,
                    None => self.emit(MicroOp::enum_write_variant_field_by_tag(
                        ref_off,
                        &access.offsets,
                        val_off,
                        access.field_size,
                    ))?,
                }
            },
            // Borrowing a variant field directly produces a field reference
            // into `dst`; the borrow derefs the enum and offsets into the heap
            // object — statically when uniform, else by runtime tag (aborting
            // when the variant does not declare the field).
            Instr::ImmBorrowVariantField {
                dst,
                owner_ty,
                field,
                src,
            }
            | Instr::MutBorrowVariantField {
                dst,
                owner_ty,
                field,
                src,
            } => {
                let access = self.resolve_variant_field(self.concrete_ty(*owner_ty)?, *field)?;
                let src_off = self.slot(*src)?.offset;
                let dst_off = self.def_slot(*dst)?.offset;
                match access.uniform_offset {
                    Some(offset) => self.emit(MicroOp::enum_borrow(src_off, offset, dst_off))?,
                    None => self.emit(MicroOp::enum_borrow_variant_field_by_tag(
                        src_off,
                        &access.offsets,
                        dst_off,
                    ))?,
                }
            },

            Instr::ForceGC => self.emit(MicroOp::ForceGC)?,
        }

        Ok(())
    }

    /// Advance the Transfer state machine after `instr` has been lowered.
    fn commit_transfer_bindings_after(&mut self, instr: &Instr<NamedSlot>) {
        // Calls manage their own Transfer state in `bind_call_returns`.
        if !clobbers_transfer(instr) {
            // Release Transfer bindings consumed by this instr's value uses.
            // Place uses leave the slot live, so their binding
            // must persist for the GC to scan at the next safe point.
            for_each_value_use(instr, |s| {
                if let NamedSlot::Transfer(j) = s {
                    self.transfer_bindings[j.0 as usize] = None;
                }
            });
            // Clear-then-commit so an instr that uses and re-defs the
            // same `Transfer(j)` ends with the new value visible.
            // Precolor guarantees distinct `j` per instr; assert it,
            // since a duplicate would drop a `TypedSlot` and corrupt
            // the safe-point heap-pointer map.
            #[cfg(debug_assertions)]
            {
                let mut seen = shared_dsa::UnorderedSet::new();
                for (j, _) in &self.pending_def_binds {
                    debug_assert!(
                        seen.insert(*j),
                        "duplicate Transfer({}) staged for one IR instr",
                        j.0,
                    );
                }
            }
            for (j, ts) in self.pending_def_binds.drain(..) {
                self.transfer_bindings[j.0 as usize] = Some(ts);
            }
        } else {
            debug_assert!(
                self.pending_def_binds.is_empty(),
                "calls must not leave a pending Transfer def bind",
            );
        }
    }

    /// Derive a [`NativeABI`] for a native call site from its arg/ret
    /// slots.
    fn derive_native_abi(&self, cs: &CallSiteInfo) -> VMResult<NativeABI> {
        let callee_base = self.ctx.frame_data_size + FRAME_METADATA_SIZE as u32;
        let to_slot = |s: &TypedSlot| FrameSlot {
            offset: s.slot.offset.0 - callee_base,
            size: s.slot.size,
        };
        let args: Vec<FrameSlot> = cs.arg_slots.iter().map(to_slot).collect();
        let returns: Vec<FrameSlot> = cs.ret_slots.iter().map(to_slot).collect();
        // The GC scans the argument map relative to the native frame while that
        // frame is on top. Argument slots are ordered and disjoint.
        let pointers = pointer_map_of_types(
            self.ctx.layouts,
            cs.arg_slots
                .iter()
                .map(|s| (s.slot.offset.0 - callee_base, s.ty)),
        )?;
        NativeABI::new(
            args,
            returns,
            pointers,
            cs.required_descriptors.clone(),
            cs.ret_slots.iter().map(|s| s.ty).collect(),
        )
        .map_err(|e| VMInternalError::new(LoweringError::NativeAbi(e)))
    }

    /// Lower one call. Args are written by reverse iteration over the
    /// arg list (reverse-order emit); soundness rests on arg positionality
    /// + return monotonicity (see `BlockAnalysis::analyze`), which
    /// guarantee a forward-only dependency graph between arg copies.
    ///
    /// Rets are placed lazily in `transfer_bindings` (Transfer rets) or copied
    /// to Home (Home rets), with no eager hoist into the next call's
    /// arg region. Lazy Transfer placement is sound because: (1) Home
    /// writes target a disjoint region; (2) `transfer_precolor`'s
    /// per-position uniqueness keeps intermediate Transfer dsts off the
    /// live ret slot; and (3) the single-use invariant bounds the
    /// bound value's last read to at or before the next call, so the
    /// callee_base region is free to be reused past that point.
    fn lower_call(
        &mut self,
        _func_ir: &FunctionIR,
        args: &[NamedSlot],
        rets: &[NamedSlot],
        reentrancy_check: ReentrancyCheck,
    ) -> VMResult<()> {
        let cs = &self.ctx.call_sites[self.call_site_cursor];

        // Debug: assert the byte-overlap precondition that makes
        // reverse-order emit sound. The upstream invariants on
        // `transfer_precolor` should always satisfy it; this guard catches
        // a layer-skipping regression at the lowering site.
        #[cfg(debug_assertions)]
        {
            let mut copies = Vec::with_capacity(args.len());
            for (j, arg_slot) in args.iter().enumerate() {
                let arg_info = self.slot(*arg_slot)?;
                copies.push(parallel_copy::Copy {
                    src: arg_info.offset,
                    dst: cs.arg_slots[j].slot.offset,
                    width: arg_info.size,
                });
            }
            debug_assert!(
                parallel_copy::reverse_emit_is_safe(&copies),
                "lower_call: reverse-order emit unsafe — arg positionality + \
                 return monotonicity should guarantee a forward-only \
                 dependency graph; an upstream invariant has likely \
                 broken."
            );
        }

        // Decreasing-j arg emit: reverse iteration places each value
        // before any later copy could clobber its source. Identity
        // copies (src == dst) are elided.
        // TODO(perf): consider an optimization: if we can safely do a bulk move here.
        for (j, arg_slot) in args.iter().enumerate().rev() {
            let arg_info = self.slot(*arg_slot)?;
            let dst_off = cs.arg_slots[j].slot.offset;
            if arg_info.offset == dst_off {
                continue;
            }
            debug_assert!(
                arg_info.size > 0,
                "lower_call: zero-width arg type. Every Move-IR type \
                 currently passed through call args has size ≥ 1; a \
                 zero-width copy means an empty/zero-sized type started \
                 flowing through the call ABI."
            );
            if arg_info.size == 8 {
                self.emit(MicroOp::Move8 {
                    dst: dst_off,
                    src: arg_info.offset,
                })?;
            } else {
                self.emit(MicroOp::Move {
                    dst: dst_off,
                    src: arg_info.offset,
                    size: arg_info.size,
                })?;
            }
        }

        match cs.native_idx {
            Some(native_idx) => {
                let abi = self.derive_native_abi(cs)?;
                self.emit(MicroOp::CallNative {
                    native_idx,
                    ty_args: cs.ty_args,
                    abi: Box::new(abi),
                })?;
            },
            None => {
                let (module_id, func_name, ty_args) =
                    (cs.callee_module_id, cs.callee_func_name, cs.ty_args);
                self.emit(match reentrancy_check {
                    ReentrancyCheck::Required => MicroOp::CallByName {
                        module_id,
                        func_name,
                        ty_args,
                    },
                    ReentrancyCheck::Exempt => MicroOp::CallByNameExempt {
                        module_id,
                        func_name,
                        ty_args,
                    },
                })?;
            },
        }
        self.call_site_cursor += 1;

        // Place each ret (Transfer rets are already written by the call).
        self.bind_call_returns(rets, &cs.ret_slots)?;
        Ok(())
    }

    /// Resolve each branch's target label to a real micro-op index, and fill
    /// in its gas fields from [`Self::block_costs`] (indexed by block label).
    ///
    /// An unconditional jump stores its target block's cost; a conditional jump
    /// stores both the taken block's cost (`gas_taken`) and the fallthrough
    /// block's cost (`gas_fallthrough`).
    fn fixup_branches(&mut self) -> VMResult<()> {
        for fixup in &self.branch_fixups {
            let idx = fixup.idx;
            // Extract the encoded label from the op, resolve it, then patch.
            let encoded = match &self.out_buf[idx] {
                MicroOp::Jump { target, .. }
                | MicroOp::JumpNotZeroU64 { target, .. }
                | MicroOp::JumpNotZeroByte { target, .. }
                | MicroOp::JumpZeroByte { target, .. }
                | MicroOp::JumpGreaterEqualU64Imm { target, .. }
                | MicroOp::JumpLessU64Imm { target, .. }
                | MicroOp::JumpGreaterU64Imm { target, .. }
                | MicroOp::JumpLessEqualU64Imm { target, .. }
                | MicroOp::JumpLessU64 { target, .. }
                | MicroOp::JumpGreaterEqualU64 { target, .. }
                | MicroOp::JumpNotEqualU64 { target, .. } => target.0,
                MicroOp::JumpIntCmp(op) => op.target.0,
                MicroOp::JumpValueCmp(op) => op.target.0,
                MicroOp::JumpValueRefCmp(op) => op.target.0,
                other => {
                    let _ = other;
                    return Err(VMInternalError::new(
                        LoweringError::UnexpectedNonBranchOpAtFixup { idx },
                    ));
                },
            };
            let label = decode_label(encoded);
            let resolved = self.resolve_label(label)?;
            // Cost of the block this branch transfers into.
            // Conditional jumps additionally need the fallthrough block's cost.
            let taken = self.block_costs[label as usize];
            let fallthrough = fixup
                .fallthrough_label
                .map(|l| self.block_costs[l.0 as usize]);
            match &mut self.out_buf[idx] {
                MicroOp::Jump { target, gas } => {
                    target.0 = resolved;
                    *gas = taken;
                },
                MicroOp::JumpNotZeroU64 {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpNotZeroByte {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpZeroByte {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpGreaterEqualU64Imm {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpLessU64Imm {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpGreaterU64Imm {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpLessEqualU64Imm {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpLessU64 {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpGreaterEqualU64 {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                }
                | MicroOp::JumpNotEqualU64 {
                    target,
                    gas_taken,
                    gas_fallthrough,
                    ..
                } => {
                    target.0 = resolved;
                    *gas_taken = taken;
                    *gas_fallthrough =
                        fallthrough.ok_or(LoweringError::ConditionalBranchNoFallthrough { idx })?;
                },
                MicroOp::JumpIntCmp(op) => {
                    op.target.0 = resolved;
                    op.gas_taken = taken;
                    op.gas_fallthrough =
                        fallthrough.ok_or(LoweringError::ConditionalBranchNoFallthrough { idx })?;
                },
                MicroOp::JumpValueCmp(op) => {
                    op.target.0 = resolved;
                    op.gas_taken = taken;
                    op.gas_fallthrough =
                        fallthrough.ok_or(LoweringError::ConditionalBranchNoFallthrough { idx })?;
                },
                MicroOp::JumpValueRefCmp(op) => {
                    op.target.0 = resolved;
                    op.gas_taken = taken;
                    op.gas_fallthrough =
                        fallthrough.ok_or(LoweringError::ConditionalBranchNoFallthrough { idx })?;
                },
                other => {
                    let _ = other;
                    return Err(VMInternalError::new(
                        LoweringError::UnexpectedNonBranchOpAtFixup { idx },
                    ));
                },
            }
        }
        Ok(())
    }

    fn resolve_label(&self, label: u16) -> VMResult<u32> {
        self.label_map
            .get(label as usize)
            .copied()
            .flatten()
            .ok_or_else(|| VMInternalError::new(LoweringError::UnresolvedLabel { label }))
    }
}

/// Encode a label index as a sentinel value in CodeOffset for later fixup.
/// Uses high bit to mark as unresolved.
fn encode_label(label: u16) -> u32 {
    0x8000_0000 | (label as u32)
}

fn decode_label(encoded: u32) -> u16 {
    debug_assert!(encoded & 0x8000_0000 != 0, "not an encoded label");
    (encoded & 0x7FFF_FFFF) as u16
}

fn imm_to_u64(imm: &ImmValue) -> VMResult<u64> {
    Ok(match imm {
        ImmValue::Bool(true) => 1,
        ImmValue::Bool(false) => 0,
        ImmValue::U8(v) => *v as u64,
        ImmValue::U16(v) => *v as u64,
        ImmValue::U32(v) => *v as u64,
        ImmValue::U64(v) => *v,
        ImmValue::I8(v) => *v as u64,
        ImmValue::I16(v) => *v as u64,
        ImmValue::I32(v) => *v as u64,
        ImmValue::I64(v) => *v as u64,
        ImmValue::U128(_) | ImmValue::U256(_) | ImmValue::I128(_) | ImmValue::I256(_) => {
            return Err(VMInternalError::new(LoweringError::U64FastPathWideImm))
        },
    })
}

/// Extract a u8 shift amount. The rhs of a Move `Shl`/`Shr` is always u8
/// by language spec; anything else is an upstream invariant violation.
fn shift_imm_u8(imm: &ImmValue) -> VMResult<u8> {
    match imm {
        ImmValue::U8(v) => Ok(*v),
        other => {
            let _ = other;
            Err(VMInternalError::new(LoweringError::ShiftImmNotU8))
        },
    }
}

/// Build an [`IntOperand`] slot arm from a Move integer type and frame
/// offset.
fn int_operand_from_slot(ty: &Type, off: FrameOffset) -> VMResult<IntOperand> {
    let int_ty = IntTy::from_type(ty).ok_or(LoweringError::ExpectedIntegerType)?;
    Ok(IntOperand::slot(int_ty, off))
}

enum EqKind {
    /// Integer comparison.
    Int,
    /// Non-integer structural comparison.
    NonIntValue,
    /// Reference: compared structurally through the pointer.
    Ref,
}

/// Classify how an equality operand of the given type is lowered.
fn eq_kind(ty: &Type) -> VMResult<EqKind> {
    Ok(match ty {
        Type::Bool
        | Type::Address
        // Signers are just addresses.
        | Type::Signer
        | Type::U8
        | Type::U16
        | Type::U32
        | Type::U64
        | Type::U128
        | Type::U256
        | Type::I8
        | Type::I16
        | Type::I32
        | Type::I64
        | Type::I128
        | Type::I256 => EqKind::Int,
        // A function slot holds a closure pointer, compared through it.
        Type::Vector { .. } | Type::Nominal { .. } | Type::Function { .. } => EqKind::NonIntValue,
        Type::ImmutRef { .. } | Type::MutRef { .. } => EqKind::Ref,
        Type::TypeParam { .. } => {
            return Err(VMInternalError::new(LoweringError::EqualityUnsupportedType))
        },
    })
}

/// Map an equality [`CmpKind`] to the `negate` flag of the structural-equality
/// ops (`false` for `Eq`, `true` for `Neq`).
fn eq_negate(op: CmpKind) -> VMResult<bool> {
    match op {
        CmpKind::Eq => Ok(false),
        CmpKind::Neq => Ok(true),
        CmpKind::Lt | CmpKind::Le | CmpKind::Gt | CmpKind::Ge => {
            Err(VMInternalError::new(LoweringError::OrderingOnNonScalar))
        },
    }
}

/// Build an [`IntOperand`] for a comparison operand. Integer types delegate to
/// [`int_operand_from_slot`]. `bool` (1 byte), `address` and `signer` (both 32
/// bytes) are flat values with only `==`/`!=` (no ordering), and comparing
/// their bit patterns is exactly value equality, so they reuse the integer
/// compare ops at the matching width.
fn cmp_operand_from_slot(ty: &Type, off: FrameOffset) -> VMResult<IntOperand> {
    match ty {
        Type::Bool => Ok(IntOperand::SlotU8(off)),
        // A signer holds an address, so it compares as a 32-byte value.
        Type::Address | Type::Signer => Ok(IntOperand::SlotU256(off)),
        Type::U8
        | Type::U16
        | Type::U32
        | Type::U64
        | Type::U128
        | Type::U256
        | Type::I8
        | Type::I16
        | Type::I32
        | Type::I64
        | Type::I128
        | Type::I256 => int_operand_from_slot(ty, off),
        Type::ImmutRef { .. }
        | Type::MutRef { .. }
        | Type::Vector { .. }
        | Type::Nominal { .. }
        | Type::Function { .. }
        | Type::TypeParam { .. } => Err(VMInternalError::new(LoweringError::ComparisonNoLowering)),
    }
}

/// Immediate counterpart of [`cmp_operand_from_slot`]: a bool immediate
/// compares as the 1-byte value `0`/`1`.
fn cmp_operand_from_imm(imm: &ImmValue) -> VMResult<IntOperand> {
    match imm {
        ImmValue::Bool(b) => Ok(IntOperand::ImmU8(*b as u8)),
        ImmValue::U8(_)
        | ImmValue::U16(_)
        | ImmValue::U32(_)
        | ImmValue::U64(_)
        | ImmValue::U128(_)
        | ImmValue::U256(_)
        | ImmValue::I8(_)
        | ImmValue::I16(_)
        | ImmValue::I32(_)
        | ImmValue::I64(_)
        | ImmValue::I128(_)
        | ImmValue::I256(_) => int_operand_from_imm(imm),
    }
}

/// Build the `StoreImm*` micro-op storing `imm` at frame offset `dst`.
/// Values store their two's-complement LE bytes directly into the slot of
/// their width.
fn store_imm_op(dst: FrameOffset, imm: &ImmValue) -> MicroOp {
    match imm {
        ImmValue::Bool(value) => MicroOp::StoreImm1 {
            dst,
            imm: *value as u8,
        },
        ImmValue::U8(value) => MicroOp::StoreImm1 { dst, imm: *value },
        ImmValue::I8(value) => MicroOp::StoreImm1 {
            dst,
            imm: *value as u8,
        },
        ImmValue::U16(value) => MicroOp::StoreImm2 {
            dst,
            imm: value.to_le_bytes(),
        },
        ImmValue::I16(value) => MicroOp::StoreImm2 {
            dst,
            imm: value.to_le_bytes(),
        },
        ImmValue::U32(value) => MicroOp::StoreImm4 {
            dst,
            imm: value.to_le_bytes(),
        },
        ImmValue::I32(value) => MicroOp::StoreImm4 {
            dst,
            imm: value.to_le_bytes(),
        },
        ImmValue::U64(value) => MicroOp::StoreImm8 {
            dst,
            imm: value.to_le_bytes(),
        },
        ImmValue::I64(value) => MicroOp::StoreImm8 {
            dst,
            imm: value.to_le_bytes(),
        },
        ImmValue::U128(value) => MicroOp::StoreImm16 {
            dst,
            imm: Box::new(value.to_le_bytes()),
        },
        ImmValue::I128(value) => MicroOp::StoreImm16 {
            dst,
            imm: Box::new(value.to_le_bytes()),
        },
        ImmValue::U256(value) => MicroOp::StoreImm32 {
            dst,
            imm: Box::new(value.to_le_bytes()),
        },
        ImmValue::I256(value) => MicroOp::StoreImm32 {
            dst,
            imm: Box::new(value.to_le_bytes()),
        },
    }
}

/// Build an [`IntOperand`] imm arm matching `imm`. The destacker emits an
/// `ImmValue` variant whose type matches the typed slot's `LdImm` source,
/// so a 1:1 map is enough here.
fn int_operand_from_imm(imm: &ImmValue) -> VMResult<IntOperand> {
    Ok(match imm {
        ImmValue::U8(v) => IntOperand::ImmU8(*v),
        ImmValue::U16(v) => IntOperand::ImmU16(*v),
        ImmValue::U32(v) => IntOperand::ImmU32(*v),
        ImmValue::U64(v) => IntOperand::ImmU64(*v),
        ImmValue::U128(v) => IntOperand::ImmU128(v.clone()),
        ImmValue::U256(v) => IntOperand::ImmU256(v.clone()),
        ImmValue::I8(v) => IntOperand::ImmI8(*v),
        ImmValue::I16(v) => IntOperand::ImmI16(*v),
        ImmValue::I32(v) => IntOperand::ImmI32(*v),
        ImmValue::I64(v) => IntOperand::ImmI64(*v),
        ImmValue::I128(v) => IntOperand::ImmI128(v.clone()),
        ImmValue::I256(v) => IntOperand::ImmI256(v.clone()),
        ImmValue::Bool(_) => return Err(VMInternalError::new(LoweringError::BoolImmNotInteger)),
    })
}
