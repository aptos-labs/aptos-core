// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Heap-object header access. The raw value read/write helpers and the owned
//! VM memory buffer ([`MemoryRegion`]) are re-exported from
//! [`mono_move_core::memory`].

use crate::{VEC_DATA_OFFSET, VEC_LENGTH_OFFSET};
pub use mono_move_core::memory::*;
use mono_move_core::{
    ClosureFuncRef, DescriptorId, CLOSURE_FLAGS_OFFSET, CLOSURE_FLAG_PERSISTENT,
    CLOSURE_FUNC_REF_OFFSET, CLOSURE_MASK_OFFSET, ENUM_TAG_OFFSET, FUNC_REF_PAYLOAD_OFFSET,
    FUNC_REF_TAG_OFFSET, FUNC_REF_TAG_RESOLVED, FUNC_REF_TAG_UNRESOLVED,
};
use move_core_types::function::ClosureMask;

/// Reads a vector's length, treating the null pointer as the empty vector.
///
/// # Safety
///
/// `ptr` is null or points to a vector allocation.
pub unsafe fn read_vec_len(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        0
    } else {
        // SAFETY: caller guarantees this is a vector.
        unsafe { read_u64(ptr, VEC_LENGTH_OFFSET) }
    }
}

/// Reads an enum heap object's variant tag.
///
/// # Safety
///
/// `obj_ptr` points to the data region of an enum heap object.
#[inline(always)]
pub unsafe fn read_enum_tag(obj_ptr: *const u8) -> u64 {
    // SAFETY: caller guarantees this is an enum object.
    unsafe { read_u64(obj_ptr, ENUM_TAG_OFFSET) }
}

/// Writes an enum heap object's variant tag.
///
/// # Safety
///
/// `obj_ptr` points to the data region of an enum heap object.
#[inline(always)]
pub unsafe fn write_enum_tag(obj_ptr: *mut u8, tag: u64) {
    // SAFETY: caller guarantees this is an enum object.
    unsafe { write_u64(obj_ptr, ENUM_TAG_OFFSET, tag) }
}

/// Writes the `func_ref` enum, the closure flags and the capture `mask` into a
/// freshly allocated closure heap object. `persistent` sets
/// [`CLOSURE_FLAG_PERSISTENT`].
///
/// # Safety
///
/// `closure` points at a live closure object, allocated under
/// [`CLOSURE_DESCRIPTOR_ID`](mono_move_core::CLOSURE_DESCRIPTOR_ID).
#[inline]
pub(crate) unsafe fn write_closure_func_ref_and_mask(
    closure: *mut u8,
    func_ref: &ClosureFuncRef,
    persistent: bool,
    mask: ClosureMask,
) {
    let (tag, payload) = match func_ref {
        ClosureFuncRef::Resolved(func_ptr) => (
            FUNC_REF_TAG_RESOLVED,
            func_ptr.as_non_null().as_ptr() as *const u8,
        ),
        ClosureFuncRef::Unresolved(func_ref) => {
            (FUNC_REF_TAG_UNRESOLVED, func_ref.as_raw_ptr() as *const u8)
        },
    };
    unsafe {
        *closure.add(CLOSURE_FUNC_REF_OFFSET + FUNC_REF_TAG_OFFSET) = tag;
        *closure.add(CLOSURE_FLAGS_OFFSET) = if persistent {
            CLOSURE_FLAG_PERSISTENT
        } else {
            0
        };
        write_ptr(
            closure,
            CLOSURE_FUNC_REF_OFFSET + FUNC_REF_PAYLOAD_OFFSET,
            payload,
        );
        write_u64(closure, CLOSURE_MASK_OFFSET, mask.bits());
    }
}

/// Whether a closure heap object carries [`CLOSURE_FLAG_PERSISTENT`].
///
/// # Safety
///
/// `closure` points at a live closure object.
#[inline]
pub(crate) unsafe fn read_closure_persistent(closure: *const u8) -> bool {
    // SAFETY: a closure object carries its flags at a fixed offset.
    unsafe { *closure.add(CLOSURE_FLAGS_OFFSET) & CLOSURE_FLAG_PERSISTENT != 0 }
}

/// Reads a closure's capture mask.
///
/// # Safety
///
/// `closure` must point to the start of a live closure object's data region,
/// and its mask field must be initialized.
#[inline]
pub(crate) unsafe fn read_closure_mask(closure: *const u8) -> ClosureMask {
    // SAFETY: In a live closure, CLOSURE_MASK_OFFSET addresses an aligned
    // `u64` field. The caller guarantees that the field is initialized.
    ClosureMask::new(unsafe { read_u64(closure, CLOSURE_MASK_OFFSET) })
}

/// Pointer to the `idx`-th element inside a vector's data region.
///
/// # Safety
/// The resulting pointer must be within the vector's allocated data region.
#[inline(always)]
pub unsafe fn vec_elem_ptr(vec_ptr: *const u8, idx: u64, elem_size: u32) -> *const u8 {
    // SAFETY: caller must uphold the documented pointer requirements.
    unsafe { vec_ptr.add(VEC_DATA_OFFSET + idx as usize * elem_size as usize) }
}

// ---------------------------------------------------------------------------
// Heap object header access (negative offsets)
// ---------------------------------------------------------------------------
//
// A heap object pointer (`obj_ptr`) points at the first byte of the object's
// data region. The 8-byte `[desc_id: u32 | size: u32]` header sits in the
// 8 bytes immediately preceding `obj_ptr` (i.e., at offsets -8 and -4). When
// `MAX_ALIGN > 8`, the allocator reserves `OBJECT_HEADER_SIZE = MAX_ALIGN`
// bytes before each data region so that the data start stays MAX_ALIGN-aligned;
// the descriptor+size pair always lives at the last 8 bytes of that reservation
// (i.e., adjacent to the data — good for cache locality, and the negative
// offsets stay invariant across MAX_ALIGN values).

/// Byte offset of `descriptor_id` (u32) from `obj_ptr`. Always `-8`.
const HEADER_DESCRIPTOR_NEG_OFFSET: isize = -8;
/// Byte offset of `size_in_bytes` (u32) from `obj_ptr`. Always `-4`.
const HEADER_SIZE_NEG_OFFSET: isize = -4;

/// Read the descriptor id from an object's header.
///
/// # Safety
/// `obj_ptr` must point to the data region of a valid heap object whose
/// header lies at `obj_ptr - 8`.
#[inline(always)]
pub(crate) unsafe fn read_descriptor(obj_ptr: *const u8) -> u32 {
    // SAFETY: caller must uphold the documented pointer requirements.
    unsafe { (obj_ptr.offset(HEADER_DESCRIPTOR_NEG_OFFSET) as *const u32).read() }
}

/// Write the descriptor id into an object's header.
///
/// # Safety
/// `obj_ptr` must point to the data region of a writable heap object whose
/// header lies at `obj_ptr - 8`.
#[inline(always)]
pub(crate) unsafe fn write_descriptor(obj_ptr: *mut u8, descriptor_id: u32) {
    // SAFETY: caller must uphold the documented pointer requirements.
    unsafe { (obj_ptr.offset(HEADER_DESCRIPTOR_NEG_OFFSET) as *mut u32).write(descriptor_id) }
}

/// Read the total object size (header + aligned payload) from the header.
///
/// # Safety
/// `obj_ptr` must point to the data region of a valid heap object whose
/// header lies at `obj_ptr - 8`.
#[inline(always)]
pub(crate) unsafe fn read_obj_size(obj_ptr: *const u8) -> u32 {
    // SAFETY: caller must uphold the documented pointer requirements.
    unsafe { (obj_ptr.offset(HEADER_SIZE_NEG_OFFSET) as *const u32).read() }
}

/// Write header fields (descriptor ID and size) for the object whose data
/// region starts at the given pointer.
///
/// # Safety
///
/// Pointer points to the data region of a valid heap object with header start
/// at [`HEADER_DESCRIPTOR_NEG_OFFSET`].
#[inline(always)]
pub unsafe fn write_object_header(obj_ptr: *mut u8, descriptor_id: DescriptorId, size: u32) {
    // SAFETY: caller must uphold the documented pointer requirements.
    unsafe {
        write_descriptor(obj_ptr, descriptor_id.as_u32());
        (obj_ptr.offset(HEADER_SIZE_NEG_OFFSET) as *mut u32).write(size)
    }
}

/// Read the forwarding pointer that the GC writes into a forwarded-from-space
/// object's first 8 data bytes.
///
/// # Safety
/// `obj_ptr` must point to the data region of a forwarded heap object (i.e.,
/// `read_descriptor(obj_ptr) == FORWARDED_MARKER`), with at least 8 bytes of
/// data region.
#[inline(always)]
pub(crate) unsafe fn read_forwarding(obj_ptr: *const u8) -> *mut u8 {
    // SAFETY: caller must uphold the documented pointer requirements.
    unsafe { (obj_ptr as *const *mut u8).read() }
}

/// Write a forwarding pointer into a from-space object's first 8 data bytes.
/// Used together with `write_descriptor(obj_ptr, FORWARDED_MARKER)` to mark
/// an object as forwarded during GC.
///
/// # Safety
/// `obj_ptr` must point to the data region of a writable heap object with
/// at least 8 bytes of data region.
#[inline(always)]
pub(crate) unsafe fn write_forwarding(obj_ptr: *mut u8, new_ptr: *mut u8) {
    // SAFETY: caller must uphold the documented pointer requirements.
    unsafe { (obj_ptr as *mut *mut u8).write(new_ptr) }
}
