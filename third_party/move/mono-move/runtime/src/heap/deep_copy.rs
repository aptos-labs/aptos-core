// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Single-pass recursive deep-copy of a heap-based value.
//!
//! TODO(metering): reimplement this with non-recursive algorithm or add
//!   depth checks.

use crate::{
    error::{RuntimeError, RuntimeInvariantViolation},
    heap::{
        heap_alloc,
        trace::{can_use_scratch, for_each_pointer_slot, TraceScratch},
        AllocationResult, Heap,
    },
    memory::{read_descriptor, read_obj_size, read_ptr, write_ptr},
};
use mono_move_core::{
    DescriptorId, DescriptorProvider, LayoutProvider, ObjectDescriptor, ObjectDescriptorInner,
    OBJECT_HEADER_SIZE,
};
use std::ptr::NonNull;

impl Heap {
    /// Copies the tree rooted at `src` and returns the new root's data pointer.
    /// Move values have no shared owned children or cycles. On the first allocation
    /// that does not fit, returns
    /// [`AllocationError::OutOfHeapMemory`](super::AllocationError::OutOfHeapMemory).
    /// The caller can collect and retry the entire copy.
    ///
    /// # Safety
    ///
    /// Source must point to the data region of a live object whose header is
    /// at `src - OBJECT_HEADER_SIZE` and is valid.
    pub(crate) unsafe fn try_deep_copy<P: DescriptorProvider + LayoutProvider + ?Sized>(
        &mut self,
        provider: &P,
        src: NonNull<u8>,
    ) -> AllocationResult<NonNull<u8>> {
        // SAFETY: caller's contract on `src`.
        let src_size = unsafe { read_obj_size(src.as_ptr()) } as usize;
        let src_desc_id = DescriptorId(unsafe { read_descriptor(src.as_ptr()) });
        debug_assert!(src_size >= OBJECT_HEADER_SIZE);

        let new_raw = heap_alloc(self, src_size, src_desc_id)?;
        // SAFETY: `heap_alloc` returns non-null on success and this is an
        // object pointer that cannot be null.
        let new = unsafe { NonNull::new_unchecked(new_raw) };

        // SAFETY: regions don't overlap (different allocations).
        unsafe {
            std::ptr::copy_nonoverlapping(
                src.as_ptr().cast_const(),
                new.as_ptr(),
                src_size - OBJECT_HEADER_SIZE,
            );
        }
        let desc = provider.descriptor(src_desc_id).ok_or_else(|| {
            RuntimeError::InvariantViolation(RuntimeInvariantViolation::DescriptorNotFound {
                descriptor_id: src_desc_id.as_u32(),
            })
        })?;

        // A byte copy is complete for a pointer-free object such as a `vector<u8>`.
        if let ObjectDescriptorInner::Trivial = desc.inner() {
            return Ok(new);
        }
        // SAFETY: `heap_alloc` gave `new` the source object's size and descriptor.
        // Its payload now contains a byte-for-byte copy of the live source payload.
        unsafe { self.copy_children(provider, desc, new)? };
        Ok(new)
    }

    /// Replaces each non-null child pointer in the new object's payload with a deep
    /// copy of that child.
    ///
    /// # Safety
    ///
    /// `new` must point to the data region of a fresh byte-for-byte copy of
    /// an object that `desc` describes, under a header with the same size and
    /// descriptor.
    // Keeping this out of line limits the stack frame used when copying a
    // pointer-free child.
    #[inline(never)]
    unsafe fn copy_children<P: DescriptorProvider + LayoutProvider + ?Sized>(
        &mut self,
        provider: &P,
        desc: &ObjectDescriptor,
        new: NonNull<u8>,
    ) -> AllocationResult<()> {
        // Each active recursive traversal needs its own scratch buffers. Only
        // descriptors with nested maps borrow from the pool, and the buffers return
        // to it on both success and error.
        let pooled = can_use_scratch(desc);
        let mut scratch = if pooled {
            self.deep_copy_scratch.pop().unwrap_or_default()
        } else {
            TraceScratch::default()
        };
        let copy_slot = |offset: usize| self.try_deep_copy_at_offset(provider, new, offset);
        // SAFETY: `new` has a valid header and the same size, descriptor, and
        // payload as its source.
        let result =
            unsafe { for_each_pointer_slot(desc, provider, new.as_ptr(), &mut scratch, copy_slot) };
        if pooled {
            self.deep_copy_scratch.push(scratch);
        }
        result
    }

    /// Deep-copy the parent's pointer at offset and patch it with the copied
    /// value.
    fn try_deep_copy_at_offset<P: DescriptorProvider + LayoutProvider + ?Sized>(
        &mut self,
        provider: &P,
        parent: NonNull<u8>,
        offset: usize,
    ) -> AllocationResult<()> {
        // SAFETY: traversal of the parent's descriptor supplied `offset` for an
        // aligned 8-byte pointer slot within the payload.
        let Some(child_src) = NonNull::new(unsafe { read_ptr(parent.as_ptr(), offset) }) else {
            return Ok(());
        };
        // SAFETY: the parent's descriptor lists this offset as a heap pointer,
        // so `child_src` points to the data region of a live object.
        let child_dst = unsafe { self.try_deep_copy(provider, child_src)? };
        // SAFETY: same slot as the read above.
        unsafe {
            write_ptr(parent.as_ptr(), offset, child_dst.as_ptr());
        }
        Ok(())
    }
}
