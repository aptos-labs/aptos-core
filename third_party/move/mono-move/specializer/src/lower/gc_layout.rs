// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Type-driven derivation of GC frame layout from monomorphic slot types.

use super::{context::LoweringContext, LoweringError};
use crate::stackless_exec_ir::FunctionIR;
use mono_move_core::{
    types::InternedType, LayoutProvider, PointerMap, PointerMapBuilder, SizedSlot, VMResult,
};

/// GC-relevant frame metadata derived for a single function.
pub struct DerivedFrameLayout {
    /// Pointer slots in home slots, relative to the start of the frame.
    pub pointers: PointerMap,
    /// Whether any non-parameter home slot contains a traced pointer.
    pub zero_frame: bool,
    /// Byte size of the parameter region.
    pub param_region_size: u32,
}

/// Derive the GC frame layout for `func_ir`. `home_slot_types` is
/// taken separately so the caller can pass a substituted view.
pub fn derive_frame_layout(
    ctx: &LoweringContext<'_>,
    func_ir: &FunctionIR,
    home_slot_types: &[InternedType],
) -> VMResult<DerivedFrameLayout> {
    // TODO(cleanup): consider whether `LoweringContext::home_slots` should carry
    // each slot's type directly, so we wouldn't need to zip with a
    // separate `home_slot_types` slice here.
    let typed_slots = ctx.home_slots.iter().zip(home_slot_types.iter().copied());
    // The builder needs values in ascending offset order. Home slots come in
    // that order unless `layout=<seed>` shuffled the locals' offsets, so sort
    // only then. Size breaks ties: a zero-sized slot must precede a sized one
    // at the same offset.
    let key = |slot: &SizedSlot| (slot.offset.0, slot.size);
    let pointers = if ctx.home_slots.is_sorted_by_key(key) {
        pointer_map_of_types(
            ctx.layouts,
            typed_slots.map(|(slot, ty)| (slot.offset.0, ty)),
        )?
    } else {
        let mut sorted: Vec<_> = typed_slots.collect();
        sorted.sort_unstable_by_key(|&(slot, _)| key(slot));
        pointer_map_of_types(
            ctx.layouts,
            sorted.into_iter().map(|(slot, ty)| (slot.offset.0, ty)),
        )?
    };

    // Byte size of the parameter region: past the last parameter.
    let param_region_size: u32 = ctx
        .home_slots
        .iter()
        .take(func_ir.num_params as usize)
        .next_back()
        .map(|s| s.offset.0 + s.size)
        .unwrap_or(0);
    // Home slots lie wholly on one side of the parameter boundary. A map ending
    // beyond it therefore contains a local that needs zeroing.
    let zero_frame = pointers.end() > param_region_size;

    Ok(DerivedFrameLayout {
        pointers,
        zero_frame,
        param_region_size,
    })
}

/// Builds a region's pointer map from non-overlapping values in ascending offset
/// order.
pub(super) fn pointer_map_of_types<L: LayoutProvider + ?Sized>(
    layouts: &L,
    values: impl IntoIterator<Item = (u32, InternedType)>,
) -> VMResult<PointerMap> {
    let mut builder = PointerMapBuilder::new(layouts);
    for (offset, ty) in values {
        builder.push_type(offset, ty).map_err(LoweringError::from)?;
    }
    Ok(builder.finish())
}
