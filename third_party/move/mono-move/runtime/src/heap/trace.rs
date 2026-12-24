// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Heap-object pointer traversal shared by garbage collection and deep copy.

use crate::{
    error::{RuntimeError, RuntimeInvariantViolation},
    memory::{read_obj_size, read_u64},
    types::{VEC_DATA_OFFSET, VEC_LENGTH_OFFSET},
};
#[cfg(debug_assertions)]
use mono_move_core::{memory::read_u32, CAPTURED_DATA_VALUES_SIZE_OFFSET};
use mono_move_core::{
    LayoutId, LayoutProvider, ObjectDescriptor, ObjectDescriptorInner, PointerMapError,
    CAPTURED_DATA_VALUES_OFFSET, CLOSURE_CAPTURED_DATA_PTR_OFFSET, ENUM_DATA_OFFSET,
    ENUM_TAG_OFFSET, OBJECT_HEADER_SIZE,
};

/// Visits every pointer slot in `desc` at its byte offset from `obj_ptr`. Nested
/// entries resolve through `layouts`. Callers can reuse `scratch` across objects.
///
/// Stops at the first visitor error. An invalid enum tag yields
/// [`RuntimeInvariantViolation::EnumTagOutOfRange`]. A missing or non-struct nested
/// layout yields a [`PointerMapError`].
///
/// # Safety
///
/// `obj_ptr` must point to the data region of a live object whose header is
/// valid and whose layout `desc` accurately describes. Every offset passed to
/// `visit` then names an 8-byte slot inside the object's payload.
#[inline(always)]
pub(crate) unsafe fn for_each_pointer_slot<L, Error>(
    desc: &ObjectDescriptor,
    layouts: &L,
    obj_ptr: *const u8,
    scratch: &mut TraceScratch,
    mut visit: impl FnMut(usize) -> Result<(), Error>,
) -> Result<(), Error>
where
    L: LayoutProvider + ?Sized,
    Error: From<RuntimeError> + From<PointerMapError>,
{
    let TraceScratch {
        pending,
        elem_offsets,
    } = scratch;
    // TODO(perf): a nested entry costs one layout lookup each time its object
    // is traced. When a descriptor is published, its map could store the slots
    // of its nested entries directly if the object has at most, say, 16 pointer
    // slots (a 64-byte map). Layout, frame and operand maps would keep nested
    // entries. The expansion must stop at that limit: a full expansion is
    // exponential in nesting depth. Visiting a map's own nested entries without
    // the work list is a smaller gain.
    match desc.inner() {
        ObjectDescriptorInner::Trivial => {},
        ObjectDescriptorInner::Closure => visit(CLOSURE_CAPTURED_DATA_PTR_OFFSET)?,
        ObjectDescriptorInner::Vector {
            elem_size,
            elem_pointers,
        } => {
            debug_assert!(*elem_size > 0, "elem_size must not be zero");
            if elem_pointers.is_empty() {
                return Ok(());
            }
            // SAFETY: length lives at `VEC_LENGTH_OFFSET` of every vector
            // payload.
            let length = unsafe { read_u64(obj_ptr, VEC_LENGTH_OFFSET) } as usize;
            let elem_size = *elem_size as usize;
            // Vector operations maintain the stored length within the allocated
            // capacity. The header size provides an independent bound for this
            // debug check.
            debug_assert!(
                // SAFETY: caller guarantees a valid header.
                VEC_DATA_OFFSET + length.saturating_mul(elem_size)
                    <= unsafe { read_obj_size(obj_ptr) } as usize - OBJECT_HEADER_SIZE,
                "vector length {length} exceeds object payload"
            );
            // Use a flat map's offsets directly. For a nested map, walk a single
            // element in place or expand the offsets once and reuse them for all
            // elements.
            let offsets = if elem_pointers.nested().is_empty() {
                elem_pointers.slots()
            } else if length < 2 {
                if length == 1 {
                    elem_pointers.for_each_slot(layouts, VEC_DATA_OFFSET, pending, visit)?;
                }
                return Ok(());
            } else {
                elem_offsets.clear();
                elem_pointers.flatten_into(layouts, pending, elem_offsets)?;
                elem_offsets.as_slice()
            };
            for index in 0..length {
                let elem_offset = VEC_DATA_OFFSET + index * elem_size;
                for &offset in offsets {
                    visit(elem_offset + offset as usize)?;
                }
            }
        },
        ObjectDescriptorInner::Struct { pointers, .. } => {
            pointers.for_each_slot(layouts, 0, pending, visit)?;
        },
        ObjectDescriptorInner::Enum {
            variant_pointers, ..
        } => {
            // SAFETY: tag lives at `ENUM_TAG_OFFSET` of every enum payload.
            let tag = unsafe { read_u64(obj_ptr, ENUM_TAG_OFFSET) } as usize;
            let Some(pointers) = variant_pointers.get(tag) else {
                return Err(Error::from(RuntimeError::InvariantViolation(
                    RuntimeInvariantViolation::EnumTagOutOfRange {
                        tag: tag as u64,
                        variant_count: variant_pointers.len(),
                    },
                )));
            };
            pointers.for_each_slot(layouts, ENUM_DATA_OFFSET, pending, visit)?;
        },
        ObjectDescriptorInner::CapturedData { pointers } => {
            // Captures with the same map can have different values-region sizes.
            // The map must fit within this object's stored `values_size`, and the
            // values region must fit within the allocation. Any trailing blob lies
            // outside the traced region.
            #[cfg(debug_assertions)]
            {
                // SAFETY: caller guarantees a captured-data object with a
                // valid header, whose values size sits at a fixed offset.
                let values_size =
                    unsafe { read_u32(obj_ptr, CAPTURED_DATA_VALUES_SIZE_OFFSET) } as usize;
                // SAFETY: caller guarantees a valid header.
                let payload = unsafe { read_obj_size(obj_ptr) } as usize - OBJECT_HEADER_SIZE;
                debug_assert!(
                    pointers.end() as usize <= values_size,
                    "captured-data pointers end at {} past the {values_size}-byte values region",
                    pointers.end()
                );
                debug_assert!(
                    CAPTURED_DATA_VALUES_OFFSET + values_size <= payload,
                    "captured-data values region of {values_size} bytes exceeds the object payload"
                );
            }
            pointers.for_each_slot(layouts, CAPTURED_DATA_VALUES_OFFSET, pending, visit)?;
        },
    }
    Ok(())
}

/// Whether any map in `desc` contains nested entries that may need scratch space.
pub(crate) fn can_use_scratch(desc: &ObjectDescriptor) -> bool {
    match desc.inner() {
        ObjectDescriptorInner::Trivial | ObjectDescriptorInner::Closure => false,
        ObjectDescriptorInner::Vector { elem_pointers, .. } => !elem_pointers.nested().is_empty(),
        ObjectDescriptorInner::Struct { pointers, .. }
        | ObjectDescriptorInner::CapturedData { pointers } => !pointers.nested().is_empty(),
        ObjectDescriptorInner::Enum {
            variant_pointers, ..
        } => variant_pointers
            .iter()
            .any(|pointers| !pointers.nested().is_empty()),
    }
}

/// Reusable traversal buffers. Flat maps require no allocation in either buffer.
#[derive(Default)]
pub(crate) struct TraceScratch {
    /// Work list for following nested values (see
    /// [`mono_move_core::PointerMap::for_each_slot`]).
    pending: Vec<(usize, LayoutId)>,
    /// Pointer-slot offsets of one vector element, expanded from an element
    /// map with nested values.
    elem_offsets: Vec<u32>,
}
