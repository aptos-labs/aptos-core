// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Bump-allocated heap with a copying garbage collector (Cheney's algorithm).
//!
//! Exposed as free functions taking explicit parameters (heap, descriptors,
//! root pool, root-walk state). This keeps the borrow surface narrow —
//! callers in the interpreter can hold auxiliary borrows (e.g. a handle into
//! the [`RootPool`]) while still invoking allocation paths that mutate only the
//! heap.

mod deep_copy;
mod trace;

use crate::{
    error::{RuntimeError, RuntimeInvariantViolation},
    global_storage::ResourceReadWriteSet,
    invariant_violation,
    memory::{
        read_descriptor, read_forwarding, read_obj_size, read_ptr, read_u64, read_vec_len,
        write_descriptor, write_enum_tag, write_forwarding, write_object_header, write_ptr,
        write_u64, MemoryRegion,
    },
    poison::{self, HeapGuard},
    types::{
        DEFAULT_HEAP_SIZE, FORWARDED_MARKER, META_SAVED_FP_OFFSET, META_SAVED_FUNC_PTR_OFFSET,
        VEC_DATA_OFFSET, VEC_LENGTH_OFFSET,
    },
    value_conv::bcs::deserialize_into,
};
use mono_move_core::{
    align_max, checked_align_max,
    native::{NativeABI, NativeExtensions},
    types::InternedType,
    DescriptorId, DescriptorProvider, Function, LayoutProvider, ObjectDescriptorInner, PerturbCell,
    PerturbConfig, PerturbCounter, PerturbStash, PointerMap, PointerMapError, ReadPin, RootPool,
    VMInternalError, VMResult, CAPTURED_DATA_VALUES_OFFSET, CLOSURE_CAPTURED_DATA_PTR_OFFSET,
    CLOSURE_DATA_SIZE, FRAME_METADATA_SIZE, MAX_ALIGN, OBJECT_HEADER_SIZE,
};
use mono_move_global_context::ExecutionGuard;
use std::{cell::RefCell, ptr::NonNull, sync::Arc};
pub(crate) use trace::{for_each_pointer_slot, TraceScratch};

// ---------------------------------------------------------------------------
// Macros
// ---------------------------------------------------------------------------

/// Call-site sugar for the allocation and GC free functions in this module.
///
/// Each macro forwards to an eponymous free function, unpacking the fields of an
/// `InterpreterContext`.
///
/// ```ignore
/// let ptr = heap::macros::alloc_obj!(self, fp, pc, func, desc_id)?;
/// ```
///
/// # Why macros and not methods
///
/// Rust lacks partial-borrow syntax: a method on `InterpreterContext` that
/// mutates a field would borrow `self` as `&mut`, conflicting with any
/// outstanding borrow of an unrelated field.
///
/// The macros live in a submodule so their `macro_rules!` names don't
/// collide with the free functions in the value namespace of this module
/// when re-exported.
pub(crate) mod macros {
    /// Forwards to [`super::alloc_obj`]. Arguments: (`$ctx`, `$fp`,
    /// `$descriptor_id`).
    macro_rules! alloc_obj {
        ($ctx:ident, $fp:expr, $pc:expr, $func:expr, $descriptor_id:expr $(,)?) => {
            $crate::heap::alloc_obj(
                &mut $ctx.heap,
                $ctx.loader.guard(),
                &mut $ctx.read_write_set,
                &$ctx.root_pool,
                &$ctx.extensions,
                $fp,
                $crate::heap::TopFrame::Function {
                    func: $func,
                    pc: $pc,
                },
                $descriptor_id,
            )
        };
    }
    pub(crate) use alloc_obj;

    /// Forwards to [`super::alloc_vec`]. Arguments: (`$ctx`, `$fp`,
    /// `$descriptor_id`, `$elem_size`, `$capacity_in_elems`).
    macro_rules! alloc_vec {
        (
            $ctx:ident,
            $fp:expr,
            $pc:expr,
            $func:expr,
            $descriptor_id:expr,
            $elem_size:expr,
            $capacity_in_elems:expr $(,)?
        ) => {
            $crate::heap::alloc_vec(
                &mut $ctx.heap,
                $ctx.loader.guard(),
                &mut $ctx.read_write_set,
                &$ctx.root_pool,
                &$ctx.extensions,
                $fp,
                $crate::heap::TopFrame::Function {
                    func: $func,
                    pc: $pc,
                },
                $descriptor_id,
                $elem_size,
                $capacity_in_elems,
            )
        };
    }
    pub(crate) use alloc_vec;

    /// Forwards to [`super::alloc_captured_data`]. Arguments: (`$ctx`, `$fp`,
    /// `$values_size`, `$descriptor_id`).
    macro_rules! alloc_captured_data {
        (
            $ctx:ident,
            $fp:expr,
            $pc:expr,
            $func:expr,
            $values_size:expr,
            $descriptor_id:expr $(,)?
        ) => {
            $crate::heap::alloc_captured_data(
                &mut $ctx.heap,
                $ctx.loader.guard(),
                &mut $ctx.read_write_set,
                &$ctx.root_pool,
                &$ctx.extensions,
                $fp,
                $crate::heap::TopFrame::Function {
                    func: $func,
                    pc: $pc,
                },
                $values_size,
                $descriptor_id,
            )
        };
    }
    pub(crate) use alloc_captured_data;

    /// Forwards to [`super::grow_vec_ref`]. Arguments: (`$ctx`, `$fp`,
    /// `$vec_ref_offset`, `$elem_size`, `$required_cap_in_elems`).
    macro_rules! grow_vec_ref {
        (
            $ctx:ident,
            $fp:expr,
            $pc:expr,
            $func:expr,
            $vec_ref_offset:expr,
            $elem_size:expr,
            $required_cap_in_elems:expr $(,)?
        ) => {
            $crate::heap::grow_vec_ref(
                &mut $ctx.heap,
                $ctx.loader.guard(),
                &mut $ctx.read_write_set,
                &$ctx.root_pool,
                &$ctx.extensions,
                $crate::heap::TopFrame::Function {
                    func: $func,
                    pc: $pc,
                },
                $fp,
                $vec_ref_offset,
                $elem_size,
                $required_cap_in_elems,
            )
        };
    }
    pub(crate) use grow_vec_ref;

    /// Forwards to [`super::gc_collect`]. Arguments: (`$ctx`,).
    macro_rules! gc_collect {
        ($ctx:ident, $fp:expr, $pc:expr, $func:expr $(,)?) => {
            $crate::heap::gc_collect(
                &mut $ctx.heap,
                $ctx.loader.guard(),
                &mut $ctx.read_write_set,
                &$ctx.root_pool,
                &$ctx.extensions,
                $fp,
                $crate::heap::TopFrame::Function {
                    func: $func,
                    pc: $pc,
                },
            )
        };
    }
    pub(crate) use gc_collect;
}

// ---------------------------------------------------------------------------
// Heap
// ---------------------------------------------------------------------------

/// Upper bound on a single `heap_alloc` request. Guards against pathological
/// allocation sizes (e.g. a corrupted descriptor or attacker-controlled
/// capacity in `alloc_vec`) before we compute a bump-pointer offset.
///
/// Set to the largest buffer the runtime creates, a session heap, so it rejects
/// only sizes no heap could ever serve. Arena segments are the same size.
const MAX_SINGLE_ALLOCATION_SIZE: usize = DEFAULT_HEAP_SIZE;

/// Heap state for a single interpreter context.
pub struct Heap {
    /// Backing memory. Swapped with a fresh `MemoryRegion` on every GC
    /// (`to_space` becomes the new `buffer`).
    pub(crate) buffer: MemoryRegion,
    /// Next free byte in `buffer` — i.e., the start of the next header
    /// reservation. Object pointers returned to callers are
    /// `bump_ptr + OBJECT_HEADER_SIZE` (data-region start). Invariant:
    /// always within `[buffer.as_ptr(), buffer.as_ptr() + buffer.len()]`
    /// and `MAX_ALIGN`-aligned.
    pub(crate) bump_ptr: *mut u8,
    /// Number of times the GC has run. Exposed for tests / diagnostics.
    pub(crate) gc_count: usize,
    /// Allocation and collection use this configuration. [`Self::set_perturb`] also
    /// initializes `object_guard` when guards are enabled.
    perturb: PerturbConfig,
    /// Guard pattern written after each object when `heap-guard` is enabled.
    object_guard: PerturbCell<HeapGuard>,
    /// Stream counter shared by poison fills for new objects (`heap`) and dead bytes (`heap-dead`).
    pub(crate) poison_fills: PerturbCounter,
    /// Requested object capacity in bytes, excluding guards. When set, guard
    /// bytes have their own room in the backing buffer. With `None`, each object
    /// and its guard must fit in the buffer's remaining space.
    pub(crate) logical_capacity: PerturbCell<Option<usize>>,
    /// Under `heap-guard`, the number of objects in the buffer, each followed
    /// by one guard.
    pub(crate) guarded_objects: PerturbCell<usize>,
    /// Evacuated semispace retained under `gc`. Its used bytes are scrubbed
    /// before the next collection reuses it as to-space.
    pub(crate) spare_space: PerturbStash<MemoryRegion>,
    /// Reusable trace buffers for recursive deep copies. Each active copy with a
    /// nested map uses a separate set. The pool starts empty.
    pub(crate) deep_copy_scratch: Vec<TraceScratch>,
}

impl Heap {
    /// Creates a heap backed by a fresh buffer of the given size.
    pub fn new(size: usize) -> Self {
        Self::from_region(MemoryRegion::new_scratch(size))
    }

    /// Creates a heap over `buffer`, with nothing allocated yet.
    ///
    /// The buffer may contain bytes from a previous session. `heap_alloc`
    /// initializes each object's full aligned size before returning it.
    pub(crate) fn from_region(buffer: MemoryRegion) -> Self {
        Self {
            bump_ptr: buffer.as_ptr(),
            buffer,
            gc_count: 0,
            perturb: PerturbConfig::NONE,
            object_guard: PerturbCell::default(),
            poison_fills: PerturbCounter::ZERO,
            logical_capacity: PerturbCell::new(None),
            guarded_objects: PerturbCell::new(0),
            spare_space: PerturbStash::EMPTY,
            deep_copy_scratch: Vec::new(),
        }
    }

    /// The perturbations the heap runs under.
    #[inline(always)]
    pub(crate) fn perturb(&self) -> PerturbConfig {
        self.perturb
    }

    /// Sets the perturbations the heap runs under, and under `heap-guard` the
    /// guard that follows every object.
    #[inline(always)]
    pub(crate) fn set_perturb(&mut self, perturb: PerturbConfig) {
        self.perturb = perturb;
        if perturb.heap_guard() {
            self.object_guard.set(HeapGuard::new(perturb));
        }
    }

    /// The guard that follows every object. Read only under `heap-guard`,
    /// where [`Self::set_perturb`] built it.
    #[inline(always)]
    fn object_guard(&self) -> HeapGuard {
        let guard = self.object_guard.get();
        debug_assert!(guard.size() != 0, "the guard is set with `heap-guard`");
        guard
    }

    /// Creates a guarded heap with `logical_capacity` bytes available for objects.
    /// Each object occupies at least 16 bytes and needs at most 24 guard bytes,
    /// so a buffer of 5/2 times the requested capacity covers both. Panics if
    /// the buffer size calculation overflows `usize`.
    #[cold]
    #[inline(never)]
    pub(crate) fn with_guard_room(guard: &ExecutionGuard<'_>, logical_capacity: usize) -> Self {
        let physical_size = logical_capacity
            .checked_mul(5)
            .map(|room| room.div_ceil(2))
            .and_then(checked_align_max)
            .expect("heap guard: the buffer size with room for guards overflows usize");
        let mut heap = Self::from_region(guard.take_region(physical_size));
        heap.logical_capacity.set(Some(logical_capacity));
        heap
    }

    /// Gives up the backing buffer, discarding everything allocated in it.
    pub(crate) fn into_region(self) -> MemoryRegion {
        self.buffer
    }

    /// Bytes allocated so far. An upper bound on how much is still live.
    pub(crate) fn used(&self) -> usize {
        self.bump_ptr as usize - self.buffer.as_ptr() as usize
    }

    /// Size of the backing buffer, in bytes.
    pub fn capacity(&self) -> usize {
        self.buffer.len()
    }

    /// Rewinds the bump pointer to the start of the buffer, discarding all allocations. The buffer
    /// is retained (no reallocation), so it's the cheap way to reuse one heap across runs.
    ///
    /// The caller must ensure no live references into the heap remain (reset the interpreter's frame
    /// and root set first, via [`InterpreterContext::reset`](crate::InterpreterContext::reset)).
    pub(crate) fn reset(&mut self) {
        self.bump_ptr = self.buffer.as_ptr();
        self.gc_count = 0;
        self.guarded_objects.set(0);
    }

    /// Returns the `heap` seed (zero if absent) and advances the shared poison
    /// counter, using its previous value as the stream for this `heap-dead` fill.
    fn next_dead_fill_pattern(&mut self) -> (u64, u64) {
        let seed = self.perturb.heap_seed().unwrap_or(0);
        let stream = self.poison_fills.advance();
        (seed, stream)
    }

    /// Bump-allocates one object of `total_size` bytes (header + payload), stamps the header with
    /// `descriptor_id`, and returns the data pointer (payload start; the header occupies the
    /// preceding [`OBJECT_HEADER_SIZE`](mono_move_core::OBJECT_HEADER_SIZE) bytes). Fails with
    /// [`RuntimeError::OutOfHeapMemory`] if the heap is full. Does not run GC.
    pub fn alloc_object(
        &mut self,
        total_size: usize,
        descriptor_id: DescriptorId,
    ) -> VMResult<NonNull<u8>> {
        heap_alloc(self, total_size, descriptor_id)
            .map_err(|e| VMInternalError::new(e.into_runtime_error()))
    }
}

/// A session heap that has been frozen: no further execution can mutate it, so
/// its allocations never move. Wrapping keeps the raw [`Heap`] methods
/// unreachable, so a holder can do nothing but keep the heap alive, which is
/// exactly what pinning a read against another transaction's heap needs.
pub struct FrozenHeap(Heap);

impl FrozenHeap {
    /// Drops the deep-copy buffers before freezing the heap because
    /// [`Self::capacity`] counts only the heap's backing buffer.
    pub fn new(mut heap: Heap) -> Self {
        heap.deep_copy_scratch = Vec::new();
        Self(heap)
    }

    /// Bytes this heap holds down for as long as it is pinned.
    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }
}

// A frozen session heap pins reads that other transactions take against it.
impl ReadPin for FrozenHeap {}

/// One [`SegmentedArena`] segment: a [`Heap`] appended to through a shared
/// reference. It is never garbage-collected or reset, so allocated objects
/// never move and pointers into it stay valid while it is pinned.
struct Segment {
    heap: RefCell<Heap>,
}

impl ReadPin for Segment {}

/// Size of one [`SegmentedArena`] segment, and so the largest value it can
/// hold. Equal to a session heap's capacity: anything a transaction can hold in
/// its heap, and so write, fits in a fresh segment and can be read back.
const SEGMENT_BYTES: usize = DEFAULT_HEAP_SIZE;

/// An append-only arena that grows by adding fixed-size segments.
///
/// Values materialized from storage stay reachable long after the transaction
/// that read them finished, so nothing here is ever reset or collected while
/// the block runs. Each allocation hands back the segment it landed in, and the
/// value pins that segment.
///
/// A segment is interior-mutable and `!Sync`, yet a pin on a segment may
/// be held by another thread. That is sound only because [`ReadPin`] exposes no
/// methods: a pin holder cannot reach the heap, and the arena's owner is the
/// only one that ever allocates in it.
//
// TODO(security): nothing caps the arena's total size. Every segment stays
// alive until the arena is dropped, so a block can grow it without bound by
// reading many large pre-block values.
pub struct SegmentedArena {
    segments: RefCell<Vec<Arc<Segment>>>,
}

impl SegmentedArena {
    /// Creates an arena with no segments. The first is allocated on the first
    /// allocation, so an owner that never allocates reserves nothing.
    pub fn new() -> Self {
        Self {
            segments: RefCell::new(vec![]),
        }
    }

    /// Deserializes `blob`, the BCS encoding of a value of type `ty`, into one
    /// segment. Returns the value and the segment to pin it by.
    pub fn deserialize(
        &self,
        guard: &ExecutionGuard<'_>,
        ty: InternedType,
        blob: &[u8],
    ) -> VMResult<(NonNull<u8>, Arc<dyn ReadPin>)> {
        let Some(layout) = guard.layout_by_ty(ty) else {
            invariant_violation!(ValueLayoutNotFound);
        };
        let Some(descriptor) = guard.struct_descriptor(ty) else {
            invariant_violation!(Unreachable(
                "stored value's type has no GC descriptor".to_string()
            ));
        };
        let total_size = OBJECT_HEADER_SIZE + layout.size as usize;

        // The flat root and everything nested under it must land in one
        // segment, so they are allocated together and retried together.
        let (obj, segment) = self.alloc_in(|heap| {
            let obj = heap.alloc_object(total_size, descriptor)?;
            // SAFETY: `obj` is a freshly reserved object sized for the value's
            // layout; `deserialize_into` writes the flat value there and puts
            // the nested allocations in the same heap.
            unsafe { deserialize_into(guard, heap, ty, blob, obj.as_ptr()) }?;
            Ok(obj)
        })?;
        Ok((obj, segment as Arc<dyn ReadPin>))
    }

    /// Runs `alloc` in the current segment, or in a fresh one when the current
    /// segment has too little room left. Returns what `alloc` produced together
    /// with the segment to pin it by.
    ///
    /// Only [`RuntimeError::OutOfHeapMemory`] is retried; any other error is
    /// returned as is. If the value does not fit even in a fresh segment, that
    /// segment's error is returned. `alloc` may run twice, and whatever it
    /// allocated in a segment it then failed in is left behind as unreachable
    /// slack.
    ///
    /// Whether this succeeds must not depend on how much the owner allocated
    /// before, or two Block-STM schedules could disagree on whether the same
    /// value can be read. Hence the retry starts from an empty segment of a
    /// fixed size.
    fn alloc_in<T>(&self, alloc: impl Fn(&mut Heap) -> VMResult<T>) -> VMResult<(T, Arc<Segment>)> {
        let mut segments = self.segments.borrow_mut();

        if let Some(current) = segments.last().cloned() {
            let result = alloc(&mut current.heap.borrow_mut());
            match result {
                Ok(value) => return Ok((value, current)),
                Err(e) if is_out_of_heap_memory(&e) => {},
                Err(e) => return Err(e),
            }
        }

        // Too little room left, or no segment yet: retire the current one and
        // grow. A value that does not fit in a fresh segment is rejected.
        //
        // TODO(completeness): ensure MonoMove limits any allocation size to
        // some fixed constant.
        let fresh = new_segment(SEGMENT_BYTES);
        let value = alloc(&mut fresh.heap.borrow_mut())?;
        segments.push(fresh.clone());
        Ok((value, fresh))
    }
}

impl Default for SegmentedArena {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether the error is the heap running out of room, which a fresh segment
/// can fix.
fn is_out_of_heap_memory(e: &VMInternalError) -> bool {
    matches!(
        e.downcast_ref::<RuntimeError>(),
        Some(RuntimeError::OutOfHeapMemory { .. })
    )
}

fn new_segment(size: usize) -> Arc<Segment> {
    #[allow(clippy::arc_with_non_send_sync)]
    Arc::new(Segment {
        heap: RefCell::new(Heap::new(size)),
    })
}

/// Outcome of a bump-allocation attempt.
#[derive(Debug)]
pub(crate) enum AllocationError {
    /// Heap is full and the requested size did not fit. GC can be triggered to
    /// free up space and continue. If after GC there is still no space for the
    /// allocation, converted to [`RuntimeError::OutOfHeapMemory`].
    OutOfHeapMemory { requested: usize },
    /// Runtime error, not recoverable.
    RuntimeError(RuntimeError),
}

pub(crate) type AllocationResult<T> = Result<T, AllocationError>;

impl From<RuntimeError> for AllocationError {
    fn from(err: RuntimeError) -> Self {
        Self::RuntimeError(err)
    }
}

impl From<PointerMapError> for AllocationError {
    fn from(err: PointerMapError) -> Self {
        Self::from(RuntimeError::from(err))
    }
}

impl AllocationError {
    /// Converts allocation error into non-recoverable [`RuntimeError`].
    pub(crate) fn into_runtime_error(self) -> RuntimeError {
        match self {
            AllocationError::OutOfHeapMemory { requested } => {
                RuntimeError::OutOfHeapMemory { requested }
            },
            AllocationError::RuntimeError(err) => err,
        }
    }
}

/// Attempts the allocation, collecting and retrying once on
/// [`AllocationError::OutOfHeapMemory`]. A failed retry returns a runtime error.
/// Under `gc`, the `*_or_gc` helpers also collect before the first attempt.
pub(crate) fn alloc_or_gc(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    try_alloc: impl Fn(&mut Heap) -> AllocationResult<NonNull<u8>>,
) -> VMResult<*mut u8> {
    if heap.perturb.gc_before_alloc() {
        gc_collect(heap, guard, rws, extra_roots, extensions, fp, top_frame)?;
    }
    match try_alloc(heap) {
        Ok(ptr) => Ok(ptr.as_ptr()),
        Err(AllocationError::OutOfHeapMemory { .. }) => {
            gc_collect(heap, guard, rws, extra_roots, extensions, fp, top_frame)?;
            try_alloc(heap)
                .map(NonNull::as_ptr)
                .map_err(|e| VMInternalError::new(e.into_runtime_error()))
        },
        Err(e) => Err(VMInternalError::new(e.into_runtime_error())),
    }
}

/// Deep-copies the value tree at `root`.
/// Automatically runs GC and retries when out of memory.
///
/// # Safety
///
/// `root` must point to the data region of a live object whose header is at
/// `root - OBJECT_HEADER_SIZE`.
pub(crate) unsafe fn deep_copy_or_gc(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    root: NonNull<u8>,
) -> VMResult<NonNull<u8>> {
    // SAFETY: `root` is a live object (this function's contract).
    let root_guard = unsafe { extra_roots.root_object(root.as_ptr()) };
    if heap.perturb.gc_before_alloc() {
        gc_collect(heap, guard, rws, extra_roots, extensions, fp, top_frame)?;
    }
    // SAFETY: the rooted object is live, so its (possibly relocated) pointer is
    // non-null.
    match unsafe { heap.try_deep_copy(guard, NonNull::new_unchecked(root_guard.ptr())) } {
        Ok(ptr) => Ok(ptr),
        Err(AllocationError::RuntimeError(err)) => Err(VMInternalError::new(err)),
        Err(AllocationError::OutOfHeapMemory { .. }) => {
            gc_collect(heap, guard, rws, extra_roots, extensions, fp, top_frame)?;
            // SAFETY: the handle kept the source live across GC; re-read its
            // relocated, still-non-null pointer.
            unsafe {
                heap.try_deep_copy(guard, NonNull::new_unchecked(root_guard.ptr()))
                    .map_err(|e| VMInternalError::new(e.into_runtime_error()))
            }
        },
    }
}

/// Deep-copies each of `sources`, returning the new root pointers in the same
/// order. Automatically runs GC and retries when out of memory.
///
/// All sources are rooted for the whole batch, so a GC triggered partway through
/// preserves and relocates the not-yet-copied ones. Because `try_deep_copy`
/// never GCs mid-copy, a *successful* pass builds every result without an
/// intervening GC, so the already-built results need no root of their own — only
/// the sources are rooted. Mirrors [`deep_copy_or_gc`]'s single
/// GC-then-retry-once policy, batched over all sources.
///
/// # Safety
///
/// Every source must point to the data region of a live object whose header is
/// at `source - OBJECT_HEADER_SIZE`.
pub(crate) unsafe fn deep_copy_batch_or_gc(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    sources: &[NonNull<u8>],
) -> VMResult<Vec<NonNull<u8>>> {
    // SAFETY: each source is a live object (this function's contract); the
    // handle keeps it live and relocated across any GC during the batch.
    let roots = sources
        .iter()
        .map(|&src| unsafe { extra_roots.root_object(src.as_ptr()) })
        .collect::<Vec<_>>();
    if heap.perturb.gc_before_alloc() {
        gc_collect(heap, guard, rws, extra_roots, extensions, fp, top_frame)?;
    }

    // First attempt. On out-of-memory, the partial copies are unrooted garbage;
    // drop them, GC (which relocates the rooted sources), and retry the whole
    // batch once.
    let mut out = Vec::with_capacity(roots.len());
    let mut needs_gc = false;
    for root in &roots {
        // SAFETY: each root holds a live object; GC keeps `root.ptr()` valid
        // and relocated.
        match unsafe { heap.try_deep_copy(guard, NonNull::new_unchecked(root.ptr())) } {
            Ok(ptr) => out.push(ptr),
            Err(AllocationError::RuntimeError(err)) => return Err(VMInternalError::new(err)),
            Err(AllocationError::OutOfHeapMemory { .. }) => {
                needs_gc = true;
                break;
            },
        }
    }
    if !needs_gc {
        return Ok(out);
    }

    gc_collect(heap, guard, rws, extra_roots, extensions, fp, top_frame)?;
    out.clear();
    for root in &roots {
        // SAFETY: as above, after relocation.
        let ptr = unsafe { heap.try_deep_copy(guard, NonNull::new_unchecked(root.ptr())) }
            .map_err(|e| VMInternalError::new(e.into_runtime_error()))?;
        out.push(ptr);
    }
    Ok(out)
}

/// Deserializes `bytes` into `dst` as a value of type `ty`. If the first attempt
/// runs out of heap, collects garbage once (with the given roots) and retries.
/// The deserialize counterpart to [`alloc_or_gc`] / [`deep_copy_or_gc`].
///
/// # Safety
///
/// `dst` must be writable for `ty`'s layout size, and `bytes` must not alias the
/// heap, since a GC may relocate heap objects.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn deserialize_or_gc(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    ty: InternedType,
    bytes: &[u8],
    dst: *mut u8,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    frame_ptr: *mut u8,
    top_frame: TopFrame<'_>,
) -> VMResult<()> {
    if heap.perturb.gc_before_alloc() {
        gc_collect(
            heap,
            guard,
            rws,
            extra_roots,
            extensions,
            frame_ptr,
            top_frame,
        )?;
    }
    // SAFETY: forwarded from this function's contract.
    match unsafe { crate::value_conv::bcs::deserialize(guard, heap, ty, bytes, dst) } {
        Ok(()) => Ok(()),
        Err(AllocationError::RuntimeError(err)) => Err(VMInternalError::new(err)),
        Err(AllocationError::OutOfHeapMemory { .. }) => {
            gc_collect(
                heap,
                guard,
                rws,
                extra_roots,
                extensions,
                frame_ptr,
                top_frame,
            )?;
            // SAFETY: as above.
            unsafe { crate::value_conv::bcs::deserialize(guard, heap, ty, bytes, dst) }
                .map_err(|e| VMInternalError::new(e.into_runtime_error()))
        },
    }
}

/// Root-walking interface for the GC. Passed to each root source that iterates
/// its allocations and calls [`Self::relocate`] per pointer, writing the
/// returned value back into the slot.
pub(crate) struct RootScanner<'a> {
    /// From-space heap.
    heap: &'a Heap,
    /// Bump cursor in to-space. Advances during relocation.
    free_ptr: *mut u8,
    /// Under `heap-guard`, the number of objects copied to to-space so far.
    guarded_copies: PerturbCell<usize>,
}

impl<'a> RootScanner<'a> {
    /// Test-only constructor. Production code only sees a
    /// `RootScanner` handed in by [`gc_collect`].
    #[cfg(test)]
    pub(crate) fn for_test(heap: &'a Heap, free_ptr: *mut u8) -> RootScanner<'a> {
        RootScanner {
            heap,
            free_ptr,
            guarded_copies: PerturbCell::new(0),
        }
    }

    /// Current to-space bump cursor.
    pub(crate) fn cursor(&self) -> usize {
        self.free_ptr as usize
    }

    /// Relocates a possibly-from-space pointer to its to-space address.
    /// address. Returns [`None`] when pointer is null or does not belong to
    /// the heap. Otherwise, returns the copy.
    ///
    /// Callers must uphold the object-header-integrity invariant
    /// documented on [`gc_collect`]: if `ptr` is in-heap, its
    /// header at `ptr - OBJECT_HEADER_SIZE` must be valid.
    pub(crate) fn relocate(&mut self, ptr: *mut u8) -> Option<*mut u8> {
        if ptr.is_null() || !is_heap_ptr(self.heap, ptr) {
            return None;
        }
        if self.heap.perturb.heap_guard() {
            return Some(self.relocate_guarded(ptr));
        }
        Some(gc_copy_object(ptr, &mut self.free_ptr))
    }

    /// [`Self::relocate`] under `heap-guard`, for an in-heap `ptr`: writes the
    /// guard after the copy when the object was not already forwarded.
    #[cold]
    #[inline(never)]
    fn relocate_guarded(&mut self, ptr: *mut u8) -> *mut u8 {
        let copy_start = self.free_ptr;
        let new_ptr = gc_copy_object(ptr, &mut self.free_ptr);
        if self.free_ptr != copy_start {
            // SAFETY: to-space has room for the guard: it holds at least what
            // from-space used, where a guard followed the object.
            self.free_ptr = unsafe { self.heap.object_guard().write(self.free_ptr) };
            // At most one copy per object of from-space: no overflow.
            self.guarded_copies.set(self.guarded_copies.get() + 1);
        }
        new_ptr
    }
}

// ---------------------------------------------------------------------------
// Allocation
// ---------------------------------------------------------------------------

/// Allocate `total_size` bytes on the heap and initialize the header.
/// `total_size` covers header + payload; the function rounds it up to
/// `MAX_ALIGN`, allocates, and writes both header fields (`descriptor_id`
/// and the aligned size) before returning the **object pointer** — the
/// data-region start at `header_start + OBJECT_HEADER_SIZE`. Callers
/// only need to populate the data region (e.g. vector length, captured
/// values).
///
/// Returns [`AllocationError::OutOfHeapMemory`] when the heap is full
/// so the caller can trigger GC and retry.
///
/// # Contract
///
/// Callers may rely on the header and must initialize payload bytes before
/// reading them. Higher-level allocators provide these additional guarantees.
///
/// - [`alloc_vec`]: the length is 0.
/// - [`alloc_vec_no_gc`]: the length is `len`.
/// - [`alloc_enum_no_gc`]: the tag is `tag`.
/// - [`alloc_obj`] for a closure: `captured_data_ptr` is null.
/// - The natives' `new_vector`: the length is `count` and every element byte
///   is zero.
///
/// Garbage collection and deep copying include all bytes of the aligned object,
/// even padding, inactive variant bytes, and unused vector capacity. Zero-filling
/// gives these bytes deterministic contents. Under `heap`, a poison fill can
/// expose accidental reads of those bytes.
pub(crate) fn heap_alloc(
    heap: &mut Heap,
    total_size: usize,
    descriptor_id: DescriptorId,
) -> AllocationResult<NonNull<u8>> {
    // Round up to MAX_ALIGN with overflow protection; the
    // `MAX_SINGLE_ALLOCATION_SIZE` check below then applies to the
    // *aligned* size so the rounding can't smuggle an oversize allocation
    // past the bound.
    let aligned_size = checked_align_max(total_size).ok_or_else(|| {
        AllocationError::from(RuntimeError::AllocationTooLarge {
            requested: total_size,
        })
    })?;
    debug_assert!(aligned_size >= OBJECT_HEADER_SIZE);
    if aligned_size > MAX_SINGLE_ALLOCATION_SIZE {
        return Err(AllocationError::from(RuntimeError::AllocationTooLarge {
            requested: aligned_size,
        }));
    }

    if heap.perturb.heap_guard() {
        return heap_alloc_guarded(heap, aligned_size, descriptor_id);
    }
    if !heap.buffer.contains_range(heap.bump_ptr, aligned_size) {
        return Err(AllocationError::OutOfHeapMemory {
            requested: aligned_size,
        });
    }

    if let Some(seed) = heap.perturb.heap_seed() {
        // SAFETY: the check above keeps the object in the buffer. The aligned
        // size is `MAX_ALIGN`-aligned (`checked_align_max` produced it), at
        // most `MAX_SINGLE_ALLOCATION_SIZE` (checked above), and at least
        // `OBJECT_HEADER_SIZE` (the `debug_assert!` above).
        Ok(unsafe { heap_alloc_poisoned(heap, aligned_size, descriptor_id, seed) })
    } else {
        unsafe {
            let header_start = heap.bump_ptr;
            heap.bump_ptr = header_start.add(aligned_size);
            // TODO(perf): this O(size) memset is redundant for `EnumNew` /
            // `PackVariant`, which immediately overwrite the tag and every field of
            // the active variant. A pack-aware non-zeroing path could skip it (a
            // material win for large/wide-variant enums). It is not a drop-in
            // change: `gc_copy_object` / `deep_copy` copy the full object image
            // including dead-variant tail and inter-field padding, which is
            // deterministically zero today because this memset is the sole
            // initializer (the backing buffer is uninitialized). Skipping it leaves
            // those bytes uninitialized. A raw byte copy of them is fine in
            // principle, but compilers (e.g. LLVM) may lower a small copy to a
            // typed integer load/store, and reading uninitialized bytes as a typed
            // value is UB, not merely a stale read.
            // Prefer zeroing only the tail/padding the active variant does not
            // write (still skipping the large active body), or audit that no
            // byte-image consumer (state commit / hashing) depends on those bytes
            // first.
            std::ptr::write_bytes(header_start, 0, aligned_size);
            let obj_ptr = header_start.add(OBJECT_HEADER_SIZE);
            write_object_header(obj_ptr, descriptor_id, aligned_size as u32);
            // SAFETY: `obj_ptr` lies inside the heap's buffer, a live allocation,
            // so it is not null.
            Ok(NonNull::new_unchecked(obj_ptr))
        }
    }
}

/// Allocates an object under `heap`. Zeroes the header, fills the payload with
/// poison, writes the header fields, and returns the payload pointer. The fill
/// uses `seed`, the heap's poison counter as its stream, and offsets relative
/// to the payload pointer.
///
/// # Safety
///
/// The buffer must hold `aligned_size` bytes from the bump pointer, and
/// `aligned_size` must be `MAX_ALIGN`-aligned, at least [`OBJECT_HEADER_SIZE`]
/// and at most [`MAX_SINGLE_ALLOCATION_SIZE`].
#[cold]
#[inline(never)]
unsafe fn heap_alloc_poisoned(
    heap: &mut Heap,
    aligned_size: usize,
    descriptor_id: DescriptorId,
    seed: u64,
) -> NonNull<u8> {
    let stream = heap.poison_fills.advance();
    let header_start = heap.bump_ptr;
    // SAFETY: the object lies in the buffer (this function's contract), which
    // the heap owns and no reference borrows. The subtraction cannot
    // underflow: the size covers the header.
    unsafe {
        heap.bump_ptr = header_start.add(aligned_size);
        std::ptr::write_bytes(header_start, 0, OBJECT_HEADER_SIZE);
        let obj_ptr = header_start.add(OBJECT_HEADER_SIZE);
        poison::fill_range(obj_ptr, 0, aligned_size - OBJECT_HEADER_SIZE, seed, stream);
        write_object_header(obj_ptr, descriptor_id, aligned_size as u32);
        // SAFETY: `obj_ptr` lies inside the heap's buffer, a live allocation,
        // so it is not null.
        NonNull::new_unchecked(obj_ptr)
    }
}

// A guard is a whole number of 8-byte words, so it keeps the bump pointer
// `MAX_ALIGN`-aligned.
const _: () = assert!(8 % MAX_ALIGN == 0);

/// The smallest object under `heap-guard`: a header and one 8-byte word, which
/// holds the forwarding pointer once a collection copies the object.
/// [`Heap::with_guard_room`] sizes the room for guards from this minimum.
const MIN_GUARDED_OBJECT_SIZE: usize = OBJECT_HEADER_SIZE + 8;

/// Allocates and initializes the object as [`heap_alloc`] does, then appends a
/// guard outside its recorded size. `aligned_size` must be `MAX_ALIGN`-aligned
/// and within the single-allocation limit. This limit excludes the guard.
///
/// When a logical capacity is set, only aligned object bytes count toward it.
/// This preserves the allocation and collection thresholds of an unguarded heap.
/// [`Heap::with_guard_room`] reserves space for all guards, so running out of
/// physical space first is an invariant violation. Without a logical capacity,
/// the buffer must have room for both the object and its guard.
#[cold]
#[inline(never)]
fn heap_alloc_guarded(
    heap: &mut Heap,
    aligned_size: usize,
    descriptor_id: DescriptorId,
) -> AllocationResult<NonNull<u8>> {
    if aligned_size < MIN_GUARDED_OBJECT_SIZE {
        return Err(AllocationError::from(RuntimeError::InvariantViolation(
            RuntimeInvariantViolation::Unreachable(format!(
                "heap guard: an object of {aligned_size} bytes is smaller than \
                 {MIN_GUARDED_OBJECT_SIZE}"
            )),
        )));
    }
    let guard = heap.object_guard();
    // Within the single-allocation limit plus at most 24 bytes: no overflow.
    let fits_buffer = heap
        .buffer
        .contains_range(heap.bump_ptr, aligned_size + guard.size());
    match heap.logical_capacity.get() {
        Some(logical_capacity) => {
            let guard_bytes = heap.guarded_objects.get().checked_mul(guard.size());
            let Some(logical_used) =
                guard_bytes.and_then(|guard_bytes| heap.used().checked_sub(guard_bytes))
            else {
                return Err(guard_accounting_violation(heap, aligned_size));
            };
            if logical_used
                .checked_add(aligned_size)
                .is_none_or(|end| end > logical_capacity)
            {
                return Err(AllocationError::OutOfHeapMemory {
                    requested: aligned_size,
                });
            }
            if !fits_buffer {
                return Err(guard_accounting_violation(heap, aligned_size));
            }
        },
        None => {
            if !fits_buffer {
                return Err(AllocationError::OutOfHeapMemory {
                    requested: aligned_size,
                });
            }
        },
    }
    let obj_ptr = if let Some(seed) = heap.perturb.heap_seed() {
        // SAFETY: the checks above keep the object in the buffer. The aligned
        // size is at least `MIN_GUARDED_OBJECT_SIZE` (checked above), so at
        // least `OBJECT_HEADER_SIZE`, and it is `MAX_ALIGN`-aligned and at most
        // `MAX_SINGLE_ALLOCATION_SIZE` (this function's precondition, which
        // `heap_alloc` checks before calling it).
        unsafe { heap_alloc_poisoned(heap, aligned_size, descriptor_id, seed) }
    } else {
        // SAFETY: the checks above keep the object and its guard in the buffer,
        // which the heap owns and no reference borrows. The aligned size is at
        // least `MIN_GUARDED_OBJECT_SIZE` (checked above), so it covers the
        // header. It is `MAX_ALIGN`-aligned and at most
        // `MAX_SINGLE_ALLOCATION_SIZE` (this function's precondition), so the
        // bump pointer stays aligned and the size fits a `u32`.
        unsafe {
            let header_start = heap.bump_ptr;
            heap.bump_ptr = header_start.add(aligned_size);
            std::ptr::write_bytes(header_start, 0, aligned_size);
            let obj_ptr = header_start.add(OBJECT_HEADER_SIZE);
            write_object_header(obj_ptr, descriptor_id, aligned_size as u32);
            // SAFETY: `obj_ptr` lies inside the heap's buffer, a live
            // allocation, so it is not null.
            NonNull::new_unchecked(obj_ptr)
        }
    };
    // SAFETY: the check above covered the guard after the object.
    heap.bump_ptr = unsafe { guard.write(heap.bump_ptr) };
    // At most one object per 16 bytes of buffer: no overflow.
    heap.guarded_objects.set(heap.guarded_objects.get() + 1);
    Ok(obj_ptr)
}

/// Reports inconsistent guard accounting. Object bytes within logical capacity
/// must fit with their guards, and total guard bytes cannot exceed heap usage.
#[cold]
#[inline(never)]
fn guard_accounting_violation(heap: &Heap, aligned_size: usize) -> AllocationError {
    AllocationError::from(RuntimeError::InvariantViolation(
        RuntimeInvariantViolation::Unreachable(format!(
            "heap guard accounting: no room for an object of {aligned_size} bytes and its guard \
             ({} bytes used by {} objects, logical capacity {:?}, buffer of {} bytes)",
            heap.used(),
            heap.guarded_objects.get(),
            heap.logical_capacity.get(),
            heap.capacity()
        )),
    ))
}

/// Reserve `total_size` bytes (object header + payload) on the heap, running a
/// GC and retrying once on out-of-memory. Shared tail of the `alloc_*` entry
/// points below, which differ only in how `total_size` is computed.
fn alloc_sized(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    total_size: usize,
    descriptor_id: DescriptorId,
) -> VMResult<*mut u8> {
    alloc_or_gc(
        heap,
        guard,
        rws,
        extra_roots,
        extensions,
        fp,
        top_frame,
        |h| heap_alloc(h, total_size, descriptor_id),
    )
}

/// Allocate a new vector object on the heap, with length 0. Its element bytes
/// must be written before they are read.
///
/// `capacity_in_elems` is the number of elements the vector can hold
/// before needing to grow — *not* a byte size. Total bytes allocated
/// are roughly `capacity_in_elems * elem_size + OBJECT_HEADER_SIZE +
/// VEC_DATA_OFFSET`, rounded up to `MAX_ALIGN`.
pub(crate) fn alloc_vec(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    descriptor_id: DescriptorId,
    elem_size: u32,
    capacity_in_elems: u64,
) -> VMResult<*mut u8> {
    let total_size = vec_alloc_size(capacity_in_elems, elem_size)?;
    if heap.perturb.heap_seed().is_some() {
        let vec_ptr = alloc_sized(
            heap,
            guard,
            rws,
            extra_roots,
            extensions,
            fp,
            top_frame,
            total_size,
            descriptor_id,
        )?;
        // SAFETY: the allocation stores the vector length at this offset.
        unsafe { write_u64(vec_ptr, VEC_LENGTH_OFFSET, 0) };
        Ok(vec_ptr)
    } else {
        // `length` defaults to 0 via heap_alloc's zero-init.
        alloc_sized(
            heap,
            guard,
            rws,
            extra_roots,
            extensions,
            fp,
            top_frame,
            total_size,
            descriptor_id,
        )
    }
}

/// Total allocation size of a vector object holding `capacity_in_elems`
/// elements.
fn vec_alloc_size(capacity_in_elems: u64, elem_size: u32) -> Result<usize, RuntimeError> {
    (capacity_in_elems as usize)
        .checked_mul(elem_size as usize)
        .and_then(|v| v.checked_add(OBJECT_HEADER_SIZE + VEC_DATA_OFFSET))
        .ok_or(RuntimeError::VecAllocSizeOverflow)
}

/// Like [`alloc_vec`], but fails rather than triggering GC when the heap is
/// full, and stamps `len` as the vector's length.
pub(crate) fn alloc_vec_no_gc(
    heap: &mut Heap,
    descriptor_id: DescriptorId,
    elem_size: u32,
    len: u64,
) -> AllocationResult<*mut u8> {
    let vec_ptr = heap_alloc(heap, vec_alloc_size(len, elem_size)?, descriptor_id)?.as_ptr();
    // SAFETY: the allocation stores the vector length at this offset.
    unsafe { write_u64(vec_ptr, VEC_LENGTH_OFFSET, len) };
    Ok(vec_ptr)
}

/// Allocates an enum object sized for its widest variant with `tag` stamped,
/// failing rather than triggering GC when the heap is full.
pub(crate) fn alloc_enum_no_gc(
    heap: &mut Heap,
    descriptor_id: DescriptorId,
    tag: u64,
    max_size_across_variants: usize,
) -> AllocationResult<*mut u8> {
    let obj_ptr = heap_alloc(
        heap,
        OBJECT_HEADER_SIZE + max_size_across_variants,
        descriptor_id,
    )?
    .as_ptr();
    // SAFETY: the allocation has enough size to write the tag.
    unsafe { write_enum_tag(obj_ptr, tag) };
    Ok(obj_ptr)
}

/// Allocate a new heap object (struct, enum, or closure). Size comes from the
/// descriptor at `descriptor_id`. A closure's `captured_data_ptr` is null. The
/// rest of the payload must be written before it is read.
pub(crate) fn alloc_obj(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    descriptor_id: DescriptorId,
) -> VMResult<*mut u8> {
    let desc = match guard.descriptor(descriptor_id) {
        Some(desc) => desc,
        None => invariant_violation!(DescriptorNotFound {
            descriptor_id: descriptor_id.as_u32(),
        }),
    };
    let payload_size = match desc.inner() {
        ObjectDescriptorInner::Struct { size, .. } => *size as usize,
        ObjectDescriptorInner::Enum { size, .. } => *size as usize,
        ObjectDescriptorInner::Closure => CLOSURE_DATA_SIZE,
        // These descriptors carry no intrinsic size, so their objects are
        // allocated through explicit-size entry points, not this path.
        ObjectDescriptorInner::Trivial
        | ObjectDescriptorInner::Vector { .. }
        | ObjectDescriptorInner::CapturedData { .. } => {
            invariant_violation!(NonAllocatableDescriptor {
                descriptor_id: descriptor_id.as_u32(),
            });
        },
    };
    let total_size = OBJECT_HEADER_SIZE + payload_size;
    if heap.perturb.heap_seed().is_some() {
        let obj_ptr = alloc_sized(
            heap,
            guard,
            rws,
            extra_roots,
            extensions,
            fp,
            top_frame,
            total_size,
            descriptor_id,
        )?;
        match desc.inner() {
            // The GC and deep copy trace `captured_data_ptr`. Initialize it to null
            // until captured data is installed. It stays null for captureless closures.
            ObjectDescriptorInner::Closure => {
                // SAFETY: a closure object holds the pointer at this offset.
                unsafe { write_ptr(obj_ptr, CLOSURE_CAPTURED_DATA_PTR_OFFSET, std::ptr::null()) }
            },
            ObjectDescriptorInner::Struct { .. }
            | ObjectDescriptorInner::Enum { .. }
            | ObjectDescriptorInner::Trivial
            | ObjectDescriptorInner::Vector { .. }
            | ObjectDescriptorInner::CapturedData { .. } => {},
        }
        Ok(obj_ptr)
    } else {
        alloc_sized(
            heap,
            guard,
            rws,
            extra_roots,
            extensions,
            fp,
            top_frame,
            total_size,
            descriptor_id,
        )
    }
}

/// Allocate a closure's captured-data object. The values-region `values_size`
/// is a parameter, not read from the descriptor, so layouts sharing a trace
/// shape share one `descriptor_id`: `Trivial` when pointer-free, else a
/// `CapturedData` descriptor.
pub(crate) fn alloc_captured_data(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    values_size: u32,
    descriptor_id: DescriptorId,
) -> VMResult<*mut u8> {
    let total_size = OBJECT_HEADER_SIZE + CAPTURED_DATA_VALUES_OFFSET + values_size as usize;
    alloc_sized(
        heap,
        guard,
        rws,
        extra_roots,
        extensions,
        fp,
        top_frame,
        total_size,
        descriptor_id,
    )
}

/// Allocate a fresh vector holding at least `required` elements, tagged with
/// `descriptor`, and move the `old` vector's contents into it (length
/// preserved), returning the new object pointer for the caller to write back.
///
/// # Safety
///
/// `old` is null or a live vector of `elem_size`-byte elements. Rooting keeps
/// it live across the allocation's GC, so its contents survive the copy. No
/// reference borrows `old`'s element storage (its elements and unused
/// capacity).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn realloc_vec(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    fp: *mut u8,
    top_frame: TopFrame<'_>,
    old: *mut u8,
    descriptor: DescriptorId,
    elem_size: u32,
    required: u64,
) -> VMResult<*mut u8> {
    // SAFETY: `old` is null or a live vector.
    let old_len = unsafe { read_vec_len(old) };
    let old_cap = if old.is_null() {
        0
    } else {
        // SAFETY: `old` is a live vector object.
        ((unsafe { read_obj_size(old) } as usize - OBJECT_HEADER_SIZE - VEC_DATA_OFFSET)
            / elem_size as usize) as u64
    };
    // Amortized doubling keeps repeated growth linear; `required` wins for a
    // large one-shot grow.
    let doubled = if old_cap == 0 { 4 } else { old_cap * 2 };
    let new_cap = doubled.max(required);
    // Root the source so its (relocated) pointer is recoverable after the GC
    // `alloc_vec` may trigger.
    // SAFETY: `old` is null or a live heap object.
    let old_handle = unsafe { extra_roots.root_object(old) };
    let new_ptr = alloc_vec(
        heap,
        guard,
        rws,
        extra_roots,
        extensions,
        fp,
        top_frame,
        descriptor,
        elem_size,
        new_cap,
    )?;
    let byte_count = old_len as usize * elem_size as usize;
    if byte_count > 0 {
        // SAFETY: the source holds `old_len` elements and `new_ptr` has room for them.
        unsafe {
            std::ptr::copy_nonoverlapping(
                old_handle.ptr().add(VEC_DATA_OFFSET),
                new_ptr.add(VEC_DATA_OFFSET),
                byte_count,
            );
        }
    }
    // SAFETY: `new_ptr` is a freshly allocated vector.
    unsafe { write_u64(new_ptr, VEC_LENGTH_OFFSET, old_len) };
    if heap.perturb.heap_dead() {
        // SAFETY: the rooted source is null or a live vector of
        // `elem_size`-byte elements whose element storage no reference borrows
        // (this function's contract). The root gives its address after any
        // collection in `alloc_vec`, and a live object's header is valid.
        unsafe { poison_abandoned_vector(heap, guard, old_handle.ptr(), elem_size) }
            .map_err(RuntimeError::from)?;
    }
    Ok(new_ptr)
}

/// Poisons the old buffer after vector growth. Skips null pointers and vectors
/// outside the session heap. Within the buffer, `heap-dead` poisons unused
/// capacity and the non-pointer bytes of the first `length` elements.
///
/// A dead frame slot can still root the old buffer until the slot is cleared.
/// Preserve its header, length, and element pointers so that the collector
/// traces the same objects with and without `heap-dead`.
///
/// Flattening a nonempty vector's element map fails if a nested entry does
/// not resolve to a struct or a slot offset exceeds `u32`.
///
/// # Safety
///
/// `vec_ptr` must be null or point to a live vector of `elem_size`-byte
/// elements whose header is valid, and nothing may borrow its element storage
/// (its elements and unused capacity).
#[cold]
#[inline(never)]
unsafe fn poison_abandoned_vector(
    heap: &mut Heap,
    descriptors: &ExecutionGuard<'_>,
    vec_ptr: *mut u8,
    elem_size: u32,
) -> Result<(), PointerMapError> {
    if vec_ptr.is_null() || !is_heap_ptr(heap, vec_ptr) {
        return Ok(());
    }
    // SAFETY: a live vector's header records its descriptor and its total
    // size, which covers the header and the length.
    let (data_size, len, descriptor_id) = unsafe {
        (
            read_obj_size(vec_ptr) as usize - OBJECT_HEADER_SIZE,
            read_vec_len(vec_ptr) as usize,
            DescriptorId(read_descriptor(vec_ptr)),
        )
    };
    let elem_pointers = match descriptors
        .descriptor(descriptor_id)
        .map(|desc| desc.inner())
    {
        Some(ObjectDescriptorInner::Vector { elem_pointers, .. }) => Some(elem_pointers),
        Some(
            ObjectDescriptorInner::Trivial
            | ObjectDescriptorInner::Struct { .. }
            | ObjectDescriptorInner::Enum { .. }
            | ObjectDescriptorInner::Closure
            | ObjectDescriptorInner::CapturedData { .. },
        )
        | None => None,
    };
    let mut pointer_offsets = Vec::new();
    if let Some(elem_pointers) = elem_pointers {
        // An empty vector has no element pointers to preserve. Flattening its
        // map could still produce exponentially many offsets as the element
        // type's nesting depth grows.
        if len > 0 {
            elem_pointers.flatten_into(descriptors, &mut Vec::new(), &mut pointer_offsets)?;
            // Flattening lists direct slots before nested ones, but the fill
            // below walks each element in byte order.
            pointer_offsets.sort_unstable();
        }
    }
    let (seed, stream) = heap.next_dead_fill_pattern();
    let elem_size = elem_size as usize;
    // The elements lie in the vector, whose size the allocation bounded, so
    // these offsets do not overflow.
    let live_end = if pointer_offsets.is_empty() {
        VEC_DATA_OFFSET
    } else {
        for index in 0..len {
            let elem_start = VEC_DATA_OFFSET + index * elem_size;
            let mut cursor = elem_start;
            // Pointer offsets are sorted and 8 bytes apart at least.
            for &offset in &pointer_offsets {
                let pointer_start = elem_start + offset as usize;
                // SAFETY: the bytes lie in element `index` of the vector, which
                // is in `heap`'s buffer (checked above), so they are writable
                // memory of that allocation. Nothing borrows them (this
                // function's contract).
                unsafe { poison::fill_range(vec_ptr, cursor, pointer_start, seed, stream) };
                cursor = pointer_start + 8;
            }
            // SAFETY: the bytes lie in element `index` of the vector, which is
            // in `heap`'s buffer (checked above), so they are writable memory
            // of that allocation. Nothing borrows them (this function's
            // contract).
            unsafe { poison::fill_range(vec_ptr, cursor, elem_start + elem_size, seed, stream) };
        }
        VEC_DATA_OFFSET + len * elem_size
    };
    // SAFETY: the rest of the data region is the vector's element storage, in
    // `heap`'s buffer (checked above), so it is writable memory of that
    // allocation. Nothing borrows it (this function's contract).
    unsafe { poison::fill_range(vec_ptr, live_end, data_size, seed, stream) };
    Ok(())
}

/// For `heap-dead`, overwrites elements `[first, first + count)` of the vector
/// at `vec_ptr`, `elem_size` bytes each, with poison. The elements must lie
/// past the vector's length.
///
/// # Safety
///
/// `vec_ptr` must point to a live vector whose capacity covers the elements,
/// and nothing may borrow them.
#[cold]
#[inline(never)]
pub(crate) unsafe fn poison_dead_elements(
    heap: &mut Heap,
    vec_ptr: *mut u8,
    first: u64,
    count: u64,
    elem_size: u32,
) {
    let elem_size = elem_size as usize;
    // The elements lie in the vector's capacity, which the allocation bounded,
    // so these products and sums do not overflow.
    let start = VEC_DATA_OFFSET + first as usize * elem_size;
    let end = start + count as usize * elem_size;
    let (seed, stream) = heap.next_dead_fill_pattern();
    // SAFETY: the elements lie in the vector (this function's contract).
    unsafe { poison::fill_range(vec_ptr, start, end, seed, stream) };
}

/// Grow a vector to at least `required_cap_in_elems` elements, accessed through
/// a fat pointer reference at `fp + vec_ref_offset`, writing the new pointer
/// back through the reference and returning it.
///
/// # Safety
///
/// `fp` must point to a valid frame and `vec_ref_offset` to a 16-byte fat
/// pointer whose target holds the current (non-null) vector pointer. The GC
/// updates that fat pointer, so it is re-read for the write-back.
pub(crate) fn grow_vec_ref(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    top_frame: TopFrame<'_>,
    fp: *mut u8,
    vec_ref_offset: usize,
    elem_size: u32,
    required_cap_in_elems: u64,
) -> VMResult<*mut u8> {
    unsafe {
        let base = read_ptr(fp, vec_ref_offset);
        let off = read_u64(fp, vec_ref_offset + 8) as usize;
        let old_ptr = read_ptr(base, off);
        // Guard the descriptor read below: an empty vector is allocated fresh,
        // never grown, so a null here is a caller-side invariant violation.
        if old_ptr.is_null() {
            invariant_violation!(GrowNullVector);
        }
        let descriptor_id = DescriptorId(read_descriptor(old_ptr));

        let new_ptr = realloc_vec(
            heap,
            guard,
            rws,
            extra_roots,
            extensions,
            fp,
            top_frame,
            old_ptr,
            descriptor_id,
            elem_size,
            required_cap_in_elems,
        )?;

        // Write the new pointer back through the (GC-updated) reference.
        let base = read_ptr(fp, vec_ref_offset);
        let off = read_u64(fp, vec_ref_offset + 8) as usize;
        write_ptr(base, off, new_ptr);
        Ok(new_ptr)
    }
}

// ---------------------------------------------------------------------------
// Garbage collection
// ---------------------------------------------------------------------------

/// Identifies the top stack frame for GC root scanning.
//
// TODO(cleanup): revisit whether this enum is the cleanest representation.
#[derive(Clone, Copy)]
pub(crate) enum TopFrame<'a> {
    /// A regular Move function frame; `pc` selects the safe-point supplement.
    Function { func: NonNull<Function>, pc: usize },
    /// A native function frame; its arg slots hold the roots.
    Native(&'a NativeABI),
}

/// Run Cheney's copying GC. Walks the call stack to find roots via
/// per-function pointer slot lists, scans the [`RootPool`], then does a
/// breadth-first copy of all reachable objects.
///
/// # Safety assumptions
///
/// Correctness relies on the following invariants maintained by the
/// interpreter and the well-formedness checker:
///
/// - **Frame metadata integrity**: each frame's saved `fp`, `func_ptr`,
///   and `pc` are written only by frame initialization and the call protocol,
///   never by user-visible data operations. A corrupted saved `fp` leads to
///   out-of-bounds stack reads (UB).
/// - **Pointer-slot accuracy**: `Function::frame_layout` (and the
///   matching `safe_point_layouts` entry, if any) together list every
///   frame offset that may hold a live heap pointer, and *only* those
///   offsets. Missing entries → dangling pointers after GC; extra
///   entries → non-pointer data reinterpreted as a pointer (UB).
/// - **Object header integrity**: the `descriptor_id` and `size` fields
///   in every heap object header are set by the allocator and never
///   overwritten by user code. Corrupted headers → wrong copy size or
///   wrong reference tracing (UB).
pub(crate) fn gc_collect(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    extra_roots: &RootPool,
    extensions: &NativeExtensions,
    frame_ptr: *mut u8,
    top_frame: TopFrame<'_>,
) -> VMResult<()> {
    if poison::checks_roots(heap.perturb) {
        // SAFETY: the frames are the ones the collection below walks, under
        // the same assumptions.
        unsafe { check_frame_roots_unpoisoned(guard, frame_ptr, top_frame) }?;
    }
    if heap.perturb.heap_guard() {
        check_heap_guards(heap)?;
    }
    heap.gc_count += 1;

    let to_space = if heap.perturb.gc_before_alloc() {
        take_spare_space(heap, guard)
    } else {
        guard.take_region(heap.capacity())
    };
    // `free_ptr` is a raw bump cursor — it points at the start of the
    // next *header* reservation, advancing by each object's total size.
    // Treating it as a raw cursor (rather than as an "object pointer"
    // biased by OBJECT_HEADER_SIZE) keeps its maximum value at
    // `to_space.end()`, which is the one-past-end address that pointer
    // arithmetic permits. A `+ H` bias would let it overshoot when all
    // of from-space survives, producing UB on `.add` / `.sub`.
    let mut scanner = RootScanner {
        heap,
        free_ptr: to_space.as_ptr(),
        guarded_copies: PerturbCell::new(0),
    };

    // Phase 1a: relocate the roots in the call stack and update their slots.
    let relocate_root = |fp: *mut u8, offset: usize| -> Result<(), RuntimeError> {
        // SAFETY: the frame walk supplies an aligned, initialized root slot
        // that the collector can update in place.
        unsafe {
            let old_ptr = read_ptr(fp, offset);
            if let Some(new_ptr) = scanner.relocate(old_ptr) {
                write_ptr(fp, offset, new_ptr);
            }
        }
        Ok(())
    };
    // SAFETY: the call metadata links live frames, and their maps identify
    // the aligned root slots the collector may read and update.
    unsafe { for_each_frame_root(guard, frame_ptr, top_frame, relocate_root) }?;

    // Phase 1b: scan the extra roots (the interpreter's pins or a native's
    // rooted handles).
    // SAFETY: GC is stop-the-world, so no handle read overlaps; the closure only
    // relocates via the scanner and never re-enters the pool.
    unsafe { extra_roots.relocate_each(|base| scanner.relocate(base)) };

    // Phase 1c: resource read-write set. Working-map and journal writes
    // point into the local heap and must be relocated alongside the call
    // stack and pinned roots.
    rws.scan(&mut scanner);

    // Phase 1d: native extension roots.
    //
    // TODO(correctness): a native holding an extension borrow across an
    // allocation makes this a hard error; revisit how to guarantee exclusive
    // access here (e.g. relocating only the disjoint root set).
    unsafe {
        extensions
            .relocate_all_roots(&mut |base| scanner.relocate(base))
            .map_err(|_| {
                RuntimeError::InvariantViolation(
                    RuntimeInvariantViolation::ExtensionBorrowedDuringGC,
                )
            })?;
    }

    // Phase 2: Cheney-style breadth-first scan of copied objects.
    gc_scan_to_space(guard, &mut scanner, &to_space)?;

    // Phase 3: swap — adopt to-space and park from-space for the next
    // collection. The bump cursor semantics match `free_ptr` directly (both
    // are raw header-start cursors).
    let RootScanner {
        free_ptr,
        guarded_copies,
        ..
    } = scanner;
    // The count describes to-space, which is about to become the buffer.
    heap.guarded_objects = guarded_copies;
    if heap.perturb.gc_before_alloc() {
        // Scrub from-space, so that a read through a pointer the collection
        // missed or failed to update returns poison instead of the old value.
        //
        // SAFETY: `[buffer start, bump_ptr)` lies in from-space, which the
        // heap owns and no reference borrows.
        unsafe { std::ptr::write_bytes(heap.buffer.as_ptr(), poison::SCRUB_BYTE, heap.used()) };
        // Reuse from-space as the next to-space. Taking a fresh region from the
        // pool would fill the entire region in debug builds on each forced GC.
        heap.spare_space
            .put(std::mem::replace(&mut heap.buffer, to_space));
    } else {
        guard.return_region(std::mem::replace(&mut heap.buffer, to_space));
    }
    heap.bump_ptr = free_ptr;
    Ok(())
}

/// Under `gc`, the to-space of a collection of `heap`: the space the previous
/// collection evacuated, if it has the buffer's size, else a region from
/// `guard`.
#[cold]
#[inline(never)]
fn take_spare_space(heap: &mut Heap, guard: &ExecutionGuard<'_>) -> MemoryRegion {
    let capacity = heap.capacity();
    match heap.spare_space.take() {
        Some(spare) if spare.len() == capacity => spare,
        Some(_) | None => guard.take_region(capacity),
    }
}

/// Checks each allocated object's guard up to the bump pointer. Before using
/// an object's recorded size to locate its guard, checks that the size is at
/// least `MIN_GUARDED_OBJECT_SIZE`, is `MAX_ALIGN`-aligned, and leaves the
/// whole guard inside the used portion of the buffer.
#[cold]
#[inline(never)]
pub(crate) fn check_heap_guards(heap: &Heap) -> VMResult<()> {
    let guard = heap.object_guard();
    let start = heap.buffer.as_ptr();
    let used = heap.used();
    let mut offset = 0usize;
    while offset < used {
        if used - offset < OBJECT_HEADER_SIZE {
            invariant_violation!(Unreachable(format!(
                "heap walk: no room for an object header at buffer offset {offset}"
            )));
        }
        // SAFETY: at least `OBJECT_HEADER_SIZE` bytes remain before the bump
        // pointer (checked above), so the size field lies in the buffer, in
        // bytes an allocation or a collection wrote. `offset` is a multiple of
        // 8, since each step is a checked `MAX_ALIGN`-aligned size plus a guard
        // of whole words, so the read is aligned. A damaged size can pass the
        // checks, so these bytes need not be a real object header.
        let obj_size = unsafe { read_obj_size(start.add(offset + OBJECT_HEADER_SIZE)) } as usize;
        let guard_end = offset
            .checked_add(obj_size)
            .and_then(|end| end.checked_add(guard.size()));
        let Some(guard_end) = guard_end.filter(|end| {
            obj_size >= MIN_GUARDED_OBJECT_SIZE && obj_size == align_max(obj_size) && *end <= used
        }) else {
            invariant_violation!(Unreachable(format!(
                "heap walk: object at buffer offset {offset} has an invalid size {obj_size}"
            )));
        };
        // SAFETY: the guard lies below the bump pointer (checked above).
        let found =
            unsafe { std::slice::from_raw_parts(start.add(offset + obj_size), guard.size()) };
        if let Some(index) = found
            .iter()
            .zip(guard.bytes())
            .position(|(byte, expected)| byte != expected)
        {
            invariant_violation!(Unreachable(format!(
                "heap guard after the object at buffer offset {offset} (size {obj_size}) changed \
                 at guard byte {index}: {:#04x}, expected {:#04x}",
                found[index],
                guard.bytes()[index]
            )));
        }
        offset = guard_end;
    }
    Ok(())
}

/// Cheney-style breadth-first scan of the objects already copied into
/// `to_space`, following their pointers until nothing new is copied.
///
/// Mutates only the scanner, so the caller decides what becomes of from-space
/// afterwards: [`gc_collect`] adopts `to_space` in place of it, while
/// [`evacuate_session_roots`] leaves it behind.
fn gc_scan_to_space<P: DescriptorProvider + LayoutProvider + ?Sized>(
    provider: &P,
    scanner: &mut RootScanner<'_>,
    to_space: &MemoryRegion,
) -> VMResult<()> {
    // Reuse the same trace buffers throughout the object scan.
    let mut scratch = TraceScratch::default();
    // `scan_ptr` is a raw cursor — header start of the next object to scan.
    // Object pointers (data starts) are `scan_ptr + H`.
    let mut scan_ptr = to_space.as_ptr();
    while (scan_ptr as usize) < scanner.cursor() {
        // SAFETY: scan_ptr advances through to-space by each object's
        // aligned size. Object headers were copied verbatim by
        // gc_copy_object, so descriptor_id and size are valid as long
        // as the object-header-integrity invariant holds (see `gc_collect`).
        unsafe {
            let obj_ptr = scan_ptr.add(OBJECT_HEADER_SIZE);
            let descriptor_id = read_descriptor(obj_ptr);
            let obj_size = read_obj_size(obj_ptr) as usize;

            if obj_size == 0 || obj_size != align_max(obj_size) {
                invariant_violation!(GcInvalidObjectSize { size: obj_size });
            }

            if descriptor_id == FORWARDED_MARKER {
                invariant_violation!(GcForwardingMarkerInToSpace);
            }
            gc_scan_object(
                provider,
                scanner,
                &mut scratch,
                obj_ptr,
                DescriptorId(descriptor_id),
            )?;

            scan_ptr = scan_ptr.add(obj_size);
            if scanner.heap.perturb.heap_guard() {
                scan_ptr = scan_ptr.add(scanner.heap.object_guard().size());
            }
        }
    }
    Ok(())
}

/// Copies everything a finished session still exposes — its written resources
/// and its native extensions — into a buffer sized to what the session
/// allocated, and returns a heap over that buffer.
///
/// `heap` is left behind untouched by the caller's standards but unusable: the
/// evacuated objects are overwritten with forwarding markers. Only the returned
/// heap may be read afterwards.
///
/// The call stack is gone by this point and the root pool is empty, so `rws`
/// and `extensions` are the complete root set. Missing a root would leave a
/// pointer into the dead buffer, so the caller must be sure of that.
///
/// `to_space` must hold at least `heap.used()` bytes, and at least
/// [`MAX_ALIGN`] so a session that allocated nothing still has a buffer a bump
/// pointer can legally address.
pub(crate) fn evacuate_session_roots<P: DescriptorProvider + LayoutProvider + ?Sized>(
    heap: &Heap,
    to_space: MemoryRegion,
    provider: &P,
    rws: &mut ResourceReadWriteSet,
    extensions: &NativeExtensions,
) -> VMResult<Heap> {
    debug_assert!(to_space.len() >= heap.used().max(MAX_ALIGN));
    let mut scanner = RootScanner {
        heap,
        free_ptr: to_space.as_ptr(),
        guarded_copies: PerturbCell::new(0),
    };

    rws.scan(&mut scanner);

    // SAFETY: execution has finished, so no native holds an extension borrow
    // and the closure cannot re-enter the extensions.
    unsafe {
        extensions
            .relocate_all_roots(&mut |base| scanner.relocate(base))
            .map_err(|_| {
                VMInternalError::new(RuntimeError::InvariantViolation(
                    RuntimeInvariantViolation::ExtensionBorrowedDuringGC,
                ))
            })?;
    }

    gc_scan_to_space(provider, &mut scanner, &to_space)?;

    let RootScanner { free_ptr, .. } = scanner;
    Ok(Heap {
        bump_ptr: free_ptr,
        buffer: to_space,
        gc_count: 0,
        perturb: heap.perturb,
        object_guard: heap.object_guard,
        poison_fills: heap.poison_fills,
        logical_capacity: PerturbCell::new(None),
        guarded_objects: scanner.guarded_copies,
        spare_space: PerturbStash::EMPTY,
        deep_copy_scratch: Vec::new(),
    })
}

/// Returns true if `ptr` is a valid object pointer (data-region start)
/// in the from-space heap buffer.
///
/// Valid obj_ptrs lie in `[start + OBJECT_HEADER_SIZE, end]`:
/// - The header at `obj_ptr - OBJECT_HEADER_SIZE` must be in-bounds
///   (lower bound).
/// - The data region `[obj_ptr, obj_ptr + payload)` must be in-bounds;
///   `obj_ptr == end` is permitted for a zero-payload object whose
///   header occupies the very last bytes of the buffer (upper bound).
///
/// Current descriptor validation enforces `payload_size > 0`, so
/// `obj_ptr == end` is unreachable in practice. The bound is written
/// to match the semantic invariant so it stays correct under future
/// changes.
pub(crate) fn is_heap_ptr(heap: &Heap, ptr: *const u8) -> bool {
    let start = heap.buffer.as_ptr() as usize;
    let end = start + heap.buffer.len();
    let p = ptr as usize;
    p >= start + OBJECT_HEADER_SIZE && p <= end
}

/// Calls `visit(fp, offset)` for each stack root, resolving nested struct
/// entries through `layouts`. A regular top frame uses its frame map and any
/// safe-point map for the current PC. A native top frame uses its ABI argument
/// map. Each caller is a regular function and uses only its frame map.
///
/// Propagates the first visitor error. A missing or non-struct nested layout
/// returns [`RuntimeInvariantViolation::PointerMap`].
///
/// # Safety
///
/// `frame_ptr` and `top_frame` must describe the live top frame. Saved
/// metadata must link each frame to its live caller, ending with a null saved
/// function pointer at the root. Each traced slot must be an initialized,
/// 8-byte-aligned pointer word within its extended frame. The visitor may
/// read or write that word.
unsafe fn for_each_frame_root<L: LayoutProvider + ?Sized>(
    layouts: &L,
    frame_ptr: *mut u8,
    top_frame: TopFrame<'_>,
    mut visit: impl FnMut(*mut u8, usize) -> Result<(), RuntimeError>,
) -> VMResult<()> {
    // All frames share this work list. Flat maps leave it empty.
    let mut pending = Vec::new();
    let mut scan = |fp: *mut u8, pointers: &PointerMap| -> VMResult<()> {
        pointers
            .for_each_slot(layouts, 0, &mut pending, |offset| visit(fp, offset))
            .map_err(VMInternalError::new)
    };
    match top_frame {
        TopFrame::Function { func, pc } => {
            // SAFETY: func is valid (this function's contract).
            let top_func = unsafe { func.as_ref() };
            scan(frame_ptr, &top_func.frame_layout.pointers)?;
            if let Some(sp_layout) = top_func.safe_point_layout_at(pc) {
                scan(frame_ptr, &sp_layout.pointers)?;
            }
        },
        TopFrame::Native(abi) => scan(frame_ptr, abi.pointers())?,
    }
    let mut fp = frame_ptr;
    loop {
        // SAFETY: each live frame has a metadata block immediately below `fp`.
        let meta = unsafe { fp.sub(FRAME_METADATA_SIZE) };
        // SAFETY: the call protocol saves the caller's function in this aligned
        // field. Root frame initialization writes null here to end the walk.
        let saved_func_ptr =
            unsafe { read_ptr(meta, META_SAVED_FUNC_PTR_OFFSET) } as *const Function;
        if saved_func_ptr.is_null() {
            return Ok(());
        }
        // SAFETY: for a non-root frame the call protocol also saves the
        // caller's frame pointer in this aligned field.
        fp = unsafe { read_ptr(meta, META_SAVED_FP_OFFSET) };
        // SAFETY: non-null (checked above), and saved functions outlive their
        // frames.
        let caller_func = unsafe { &*saved_func_ptr };
        scan(fp, &caller_func.frame_layout.pointers)?;
    }
}

/// Rejects a frame root containing the poison mark before [`gc_collect`]
/// relocates any objects or updates any roots. The mark can come from an
/// unwritten slot or from reading poisoned or scrubbed memory.
///
/// # Safety
///
/// The frame chain and root slots must satisfy [`for_each_frame_root`]'s
/// safety requirements.
#[cold]
#[inline(never)]
unsafe fn check_frame_roots_unpoisoned<L: LayoutProvider + ?Sized>(
    layouts: &L,
    frame_ptr: *mut u8,
    top_frame: TopFrame<'_>,
) -> VMResult<()> {
    let check_root = |fp: *mut u8, offset: usize| -> Result<(), RuntimeError> {
        // SAFETY: the frame walk supplies an aligned, initialized pointer word.
        let value = unsafe { read_ptr(fp, offset) } as u64;
        if poison::is_poison(value) {
            return Err(RuntimeError::InvariantViolation(
                RuntimeInvariantViolation::Unreachable(format!(
                    "GC root at frame offset {offset} holds the poison value {value:#018x}"
                )),
            ));
        }
        Ok(())
    };
    // SAFETY: forwarded from this function's contract.
    unsafe { for_each_frame_root(layouts, frame_ptr, top_frame, check_root) }
}

/// Copy a single object from the old heap into to-space at `*free_ptr`,
/// writing a forwarding pointer in the old location. If the object is
/// already forwarded, just return the forwarding address.
///
/// `old_ptr` and the returned pointer are *object pointers* (data-region
/// starts); the header lives at `obj_ptr - OBJECT_HEADER_SIZE`. The
/// forwarding pointer is parked at offset 0 of the data region (over the
/// old object's first 8 payload bytes), and the descriptor field at
/// `obj_ptr - 8` is overwritten with `FORWARDED_MARKER`.
///
/// `*free_ptr` is a raw bump cursor in to-space (header start of the
/// next slot); after this call it advances by `obj_size`.
///
/// # Safety
///
/// - `old_ptr` must point to the data region of a live object in
///   from-space. Its `descriptor_id` and `size` header fields must be
///   valid (see object-header-integrity invariant on [`gc_collect`]).
/// - `*free_ptr` must point into to-space with at least `obj_size` bytes
///   (header + payload) of room ahead.
/// - The from-space object must not have been partially overwritten
///   except by a prior call to this function (which installs a
///   forwarding marker).
fn gc_copy_object(old_ptr: *mut u8, free_ptr: &mut *mut u8) -> *mut u8 {
    unsafe {
        let descriptor_id = read_descriptor(old_ptr);

        if descriptor_id == FORWARDED_MARKER {
            return read_forwarding(old_ptr);
        }

        let obj_size = read_obj_size(old_ptr) as usize;
        debug_assert!(
            obj_size >= OBJECT_HEADER_SIZE && obj_size == align_max(obj_size),
            "gc_copy_object: invalid object size {}",
            obj_size
        );

        // Move the `[header | payload]` block from from-space to
        // to-space, then advance the raw bump cursor by `obj_size`. The
        // returned obj_ptr is `new_header_start + H`.
        let new_header_start = *free_ptr;
        std::ptr::copy_nonoverlapping(old_ptr.sub(OBJECT_HEADER_SIZE), new_header_start, obj_size);
        *free_ptr = new_header_start.add(obj_size);
        let new_ptr = new_header_start.add(OBJECT_HEADER_SIZE);

        write_descriptor(old_ptr, FORWARDED_MARKER);
        write_forwarding(old_ptr, new_ptr);

        new_ptr
    }
}

/// Scan a copied object in to-space for internal heap references and
/// forward each from-space reference to a new or existing copy in to-space.
/// The scan reuses `scratch` across objects with nested maps.
///
/// # Safety
///
/// - `obj_ptr` must point to a valid, fully-copied object in to-space.
/// - `descriptor_id` must match the object's actual type.
/// - The `ObjectDescriptor` at `descriptor_id` must accurately describe
///   the reference layout of the object.
/// - The scanner's free pointer must be at the next free byte in to-space,
///   with room for every object copied during the scan.
fn gc_scan_object<P: DescriptorProvider + LayoutProvider + ?Sized>(
    provider: &P,
    scanner: &mut RootScanner<'_>,
    scratch: &mut TraceScratch,
    obj_ptr: *mut u8,
    descriptor_id: DescriptorId,
) -> VMResult<()> {
    let desc = match provider.descriptor(descriptor_id) {
        Some(d) => d,
        None => invariant_violation!(DescriptorNotFound {
            descriptor_id: descriptor_id.as_u32(),
        }),
    };

    let relocate_slot = |offset: usize| -> Result<(), RuntimeError> {
        // SAFETY: the descriptor locates an aligned pointer slot in the
        // payload. The copy preserves the source's initialized pointer word.
        let old_ptr = unsafe { read_ptr(obj_ptr, offset) };
        if let Some(new_ptr) = scanner.relocate(old_ptr) {
            // SAFETY: the collector owns the to-space copy, so the aligned
            // slot read above is writable.
            unsafe { write_ptr(obj_ptr, offset, new_ptr) };
        }
        Ok(())
    };
    // SAFETY: caller guarantees `obj_ptr` is a fully-copied object with a
    // valid header, described by `desc`.
    unsafe { for_each_pointer_slot(desc, provider, obj_ptr, scratch, relocate_slot) }
        .map_err(VMInternalError::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{global_storage::WriteClass, types::DEFAULT_HEAP_SIZE};
    use mono_move_alloc::GlobalArenaPtr;
    use mono_move_core::{
        storage::resource_provider::{InMemoryStorageKey, NoResourceProvider},
        types::{Type, EMPTY_TYPE_LIST},
        value_layout::FUNCTION_LAYOUT_ID,
        BcsSize, DescriptorAndLayoutTables, FieldValueLayout, LayoutFlags, ModuleId, NestedValue,
        ObjectDescriptor, PointerMap, PointerMapBuilder, ValueLayout, TRIVIAL_DESCRIPTOR_ID,
    };
    use mono_move_global_context::GlobalContext;
    use move_core_types::account_address::AccountAddress;

    // An `InternedType` is just an arena pointer, so a `'static` node gives a
    // stable one without standing up an interner.
    static TY: Type = Type::U64;

    fn test_guard(ctx: &GlobalContext) -> ExecutionGuard<'_> {
        ctx.try_execution_context(0)
            .expect("worker 0 arena is free in a fresh context")
    }

    /// Runs `body` with the frame pointer and top frame of a native frame
    /// without pointer slots, on a stack whose zeroed metadata (a null saved
    /// function) ends the walk of caller frames.
    fn with_empty_native_frame<R>(body: impl FnOnce(*mut u8, TopFrame<'_>) -> R) -> R {
        let mut stack = [0u64; 4];
        let frame_ptr = stack
            .as_mut_ptr()
            .cast::<u8>()
            .wrapping_add(FRAME_METADATA_SIZE);
        let abi = NativeABI::new(vec![], vec![], PointerMap::empty(), vec![], vec![])
            .expect("an empty ABI");
        body(frame_ptr, TopFrame::Native(&abi))
    }

    /// Collects `heap` with `roots` and the frame of [`with_empty_native_frame`]
    /// as its only roots.
    fn collect_with_roots(
        heap: &mut Heap,
        guard: &ExecutionGuard<'_>,
        roots: &RootPool,
    ) -> VMResult<()> {
        with_empty_native_frame(|frame_ptr, top_frame| {
            gc_collect(
                heap,
                guard,
                &mut ResourceReadWriteSet::new(),
                roots,
                &NativeExtensions::new(),
                frame_ptr,
                top_frame,
            )
        })
    }

    fn test_key() -> InMemoryStorageKey {
        InMemoryStorageKey::Resource {
            address: AccountAddress::ONE,
            ty: GlobalArenaPtr::from_static(&TY),
        }
    }

    #[test]
    fn heap_gives_back_the_region_it_was_built_on() {
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = test_guard(&ctx);

        let region = guard.take_region(DEFAULT_HEAP_SIZE);
        let base = region.as_ptr();

        let mut heap = Heap::from_region(region);
        assert_eq!(heap.capacity(), DEFAULT_HEAP_SIZE);
        assert_eq!(heap.used(), 0);
        heap.alloc_object(OBJECT_HEADER_SIZE + 8, TRIVIAL_DESCRIPTOR_ID)
            .expect("heap has room for one small object");

        let region = heap.into_region();
        assert_eq!(region.as_ptr(), base);
        assert_eq!(region.len(), DEFAULT_HEAP_SIZE);
        guard.return_region(region);
    }

    #[test]
    fn collection_under_gc_scrubs_evacuated_space() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = test_guard(&ctx);
        let mut heap = Heap::from_region(guard.take_region(1 << 15));
        heap.set_perturb(PerturbConfig::parse("gc").expect("the spec is well formed"));
        for _ in 0..4 {
            heap.alloc_object(OBJECT_HEADER_SIZE + 8, TRIVIAL_DESCRIPTOR_ID)
                .expect("heap has room for a small object");
        }
        let from_space = heap.buffer.as_ptr();
        let used = heap.used();

        collect_with_roots(&mut heap, &guard, &RootPool::new()).expect("the collection succeeds");
        assert_eq!(heap.gc_count, 1);
        assert_eq!(heap.used(), 0, "nothing was live");

        // SAFETY: the evacuated region is the heap's spare, allocated and
        // unborrowed, and `used` bytes of it were written by the allocations.
        let evacuated = unsafe { std::slice::from_raw_parts(from_space, used) };
        assert!(evacuated.iter().all(|byte| *byte == 0xA5));
    }

    #[test]
    fn collections_under_gc_alternate_between_two_buffers() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        const SIZE: usize = 1 << 15;
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = test_guard(&ctx);
        let mut heap = Heap::from_region(guard.take_region(SIZE));
        heap.set_perturb(PerturbConfig::parse("gc").expect("the spec is well formed"));
        let mut buffers = vec![heap.buffer.as_ptr()];
        for _ in 0..3 {
            heap.alloc_object(OBJECT_HEADER_SIZE + 8, TRIVIAL_DESCRIPTOR_ID)
                .expect("heap has room for a small object");
            collect_with_roots(&mut heap, &guard, &RootPool::new())
                .expect("the collection succeeds");
            buffers.push(heap.buffer.as_ptr());
        }
        assert_ne!(buffers[0], buffers[1]);
        assert_eq!(buffers[2], buffers[0]);
        assert_eq!(buffers[3], buffers[1]);

        // Neither buffer went back to the pool, which would hand it out again.
        let other = guard.take_region(SIZE);
        assert!(!buffers.contains(&other.as_ptr()), "the pool held a buffer");
        guard.return_region(other);
    }

    #[test]
    fn heap_poisoning_fills_the_payload_of_new_objects() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        const PAYLOAD: usize = 24;
        let payload_words = |heap: &mut Heap| -> Vec<u64> {
            let obj = heap
                .alloc_object(OBJECT_HEADER_SIZE + PAYLOAD, TRIVIAL_DESCRIPTOR_ID)
                .expect("heap has room for a small object")
                .as_ptr();
            // SAFETY: the object was just allocated with a 24-byte payload,
            // behind its header.
            unsafe {
                assert_eq!(read_descriptor(obj), TRIVIAL_DESCRIPTOR_ID.0);
                assert_eq!(read_obj_size(obj) as usize, OBJECT_HEADER_SIZE + PAYLOAD);
                (0..PAYLOAD / 8)
                    .map(|index| read_u64(obj, index * 8))
                    .collect()
            }
        };

        let mut plain = Heap::new(4096);
        assert_eq!(payload_words(&mut plain), [0; PAYLOAD / 8]);
        let mut poisoned = Heap::new(4096);
        poisoned.set_perturb(PerturbConfig::parse("heap=5").expect("the spec is well formed"));
        let first = payload_words(&mut poisoned);
        let second = payload_words(&mut poisoned);
        assert!(
            first
                .iter()
                .chain(&second)
                .all(|word| poison::is_poison(*word)),
            "{first:x?} {second:x?}"
        );
        assert_ne!(first, second, "each allocation has its own stream");
    }

    #[test]
    fn heap_dead_growth_poisons_the_old_buffer_behind_its_header() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        const LEN: u64 = 3;
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = test_guard(&ctx);
        let grow = |perturb: PerturbConfig| -> (u32, u32, u64, Vec<u64>, Vec<u64>) {
            let mut heap = Heap::new(4096);
            heap.set_perturb(perturb);
            let old = alloc_vec_no_gc(&mut heap, TRIVIAL_DESCRIPTOR_ID, 8, LEN)
                .expect("heap has room for the vector");
            for index in 0..LEN {
                // SAFETY: the vector holds `LEN` 8-byte elements.
                unsafe { write_u64(old, VEC_DATA_OFFSET + index as usize * 8, 100 + index) };
            }
            let new = with_empty_native_frame(|frame_ptr, top_frame| {
                // SAFETY: `old` is a live vector of 8-byte elements, and no
                // reference borrows its element storage.
                unsafe {
                    realloc_vec(
                        &mut heap,
                        &guard,
                        &mut ResourceReadWriteSet::new(),
                        &RootPool::new(),
                        &NativeExtensions::new(),
                        frame_ptr,
                        top_frame,
                        old,
                        TRIVIAL_DESCRIPTOR_ID,
                        8,
                        LEN + 1,
                    )
                }
            })
            .expect("the growth succeeds");
            assert_eq!(heap.gc_count, 0, "the heap has room, so nothing moved");
            // SAFETY: both vectors are live in `heap`. The old one keeps its
            // header and its 8-byte-aligned data region.
            unsafe {
                let old_capacity = (read_obj_size(old) as usize - OBJECT_HEADER_SIZE - 8) / 8;
                let old_words = (0..old_capacity)
                    .map(|index| read_u64(old, VEC_DATA_OFFSET + index * 8))
                    .collect();
                let new_words = (0..LEN as usize)
                    .map(|index| read_u64(new, VEC_DATA_OFFSET + index * 8))
                    .collect();
                assert_eq!(read_vec_len(new), LEN);
                (
                    read_descriptor(old),
                    read_obj_size(old),
                    read_vec_len(old),
                    old_words,
                    new_words,
                )
            }
        };

        let (descriptor, size, len, old_words, new_words) = grow(PerturbConfig::NONE);
        let expected_size = align_max(OBJECT_HEADER_SIZE + 8 + LEN as usize * 8) as u32;
        assert_eq!(
            (descriptor, size, len),
            (TRIVIAL_DESCRIPTOR_ID.0, expected_size, LEN)
        );
        assert_eq!(old_words, [100, 101, 102]);
        assert_eq!(new_words, [100, 101, 102]);

        let heap_dead = PerturbConfig::parse("heap-dead").expect("the spec is well formed");
        let (descriptor, size, len, old_words, new_words) = grow(heap_dead);
        assert_eq!(
            (descriptor, size, len),
            (TRIVIAL_DESCRIPTOR_ID.0, expected_size, LEN)
        );
        assert!(
            old_words.iter().all(|word| poison::is_poison(*word)),
            "{old_words:x?}"
        );
        assert_eq!(new_words, [100, 101, 102]);
    }

    /// On growth, `heap-dead` must preserve the old vector's length and both
    /// direct and nested pointer slots. In each element, only the word at
    /// byte offset 32 should be poisoned.
    #[test]
    fn heap_dead_growth_keeps_pointers_inside_nested_element_values() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        const LEN: u64 = 2;
        const ELEM_SIZE: u32 = 48;
        const WORDS_PER_ELEM: usize = ELEM_SIZE as usize / 8;
        const NON_POINTER_OFFSET: usize = 32;
        static MODULE_ID: ModuleId =
            ModuleId::new(AccountAddress::ONE, GlobalArenaPtr::from_static("test"));
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = test_guard(&ctx);
        let nominal = |name: &'static str| {
            guard.intern_nominal(
                GlobalArenaPtr::from_static(&MODULE_ID),
                GlobalArenaPtr::from_static(name),
                EMPTY_TYPE_LIST,
            )
        };

        let fields = (0..3)
            .map(|index| FieldValueLayout {
                offset: 8 * index,
                id: FUNCTION_LAYOUT_ID,
                name: GlobalArenaPtr::from_static("f"),
            })
            .collect::<Box<[_]>>();
        let triple_layout = ValueLayout::struct_layout(
            &guard,
            Some(nominal("Triple")),
            24,
            8,
            BcsSize::AtLeast(0),
            LayoutFlags::empty(),
            fields,
        )
        .expect("a valid struct layout");
        let triple = guard
            .publish_layout(triple_layout)
            .expect("a nominal layout is published");

        let mut builder = PointerMapBuilder::new(&guard);
        for (offset, id) in [
            (0, FUNCTION_LAYOUT_ID),
            (8, triple),
            (40, FUNCTION_LAYOUT_ID),
        ] {
            builder
                .push_value(offset, id)
                .expect("the values ascend without overlap");
        }
        let elem_pointers = builder
            .finish_within(ELEM_SIZE)
            .expect("the values fit in the element");
        assert_eq!(elem_pointers.slots(), [0, 40]);
        assert_eq!(elem_pointers.nested(), [NestedValue {
            offset: 8,
            layout: triple
        }]);
        let mut flattened = vec![];
        elem_pointers
            .flatten_into(&guard, &mut vec![], &mut flattened)
            .expect("the nested layout is published");
        assert_eq!(flattened, [0, 40, 8, 16, 24]);
        let descriptor = guard.publish_vec_descriptor(nominal("Element"), ELEM_SIZE, elem_pointers);

        let mut heap = Heap::new(4096);
        heap.set_perturb(PerturbConfig::parse("heap-dead").expect("the spec is well formed"));
        let old = alloc_vec_no_gc(&mut heap, descriptor, ELEM_SIZE, LEN)
            .expect("heap has room for the vector");
        let word_count = LEN as usize * WORDS_PER_ELEM;
        for index in 0..word_count {
            // SAFETY: the index stays within the old vector's aligned word storage.
            unsafe { write_u64(old, VEC_DATA_OFFSET + index * 8, 100 + index as u64) };
        }
        with_empty_native_frame(|frame_ptr, top_frame| {
            // SAFETY: `old` is a live vector of `ELEM_SIZE`-byte elements with
            // no outstanding borrows of its storage. Both buffers fit in the
            // heap and `heap-dead` alone never forces GC, so the collector
            // cannot follow the test values stored in the pointer slots.
            unsafe {
                realloc_vec(
                    &mut heap,
                    &guard,
                    &mut ResourceReadWriteSet::new(),
                    &RootPool::new(),
                    &NativeExtensions::new(),
                    frame_ptr,
                    top_frame,
                    old,
                    descriptor,
                    ELEM_SIZE,
                    LEN + 1,
                )
            }
        })
        .expect("the growth succeeds");
        assert_eq!(heap.gc_count, 0, "the heap has room, so nothing moved");

        // SAFETY: growth did not collect, so `old` still points to its original
        // allocation. Its length and all element words are aligned and initialized.
        unsafe {
            assert_eq!(read_vec_len(old), LEN);
            for index in 0..word_count {
                let word = read_u64(old, VEC_DATA_OFFSET + index * 8);
                if index % WORDS_PER_ELEM * 8 == NON_POINTER_OFFSET {
                    assert!(poison::is_poison(word), "word {index}: {word:#018x}");
                } else {
                    assert_eq!(word, 100 + index as u64, "word {index}");
                }
            }
        }
    }

    #[test]
    #[cfg(not(miri))]
    fn heap_guard_follows_every_object_and_is_checked() {
        if !PerturbConfig::AVAILABLE {
            return;
        }
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = test_guard(&ctx);
        let mut heap = Heap::from_region(guard.take_region(1 << 15));
        heap.set_perturb(
            PerturbConfig::parse("heap=4,heap-guard").expect("the spec is well formed"),
        );
        let heap_guard = HeapGuard::new(heap.perturb);
        assert!([8, 16, 24].contains(&heap_guard.size()));

        let payloads = [8usize, 24, 40];
        let objects = payloads.map(|payload| {
            heap.alloc_object(OBJECT_HEADER_SIZE + payload, TRIVIAL_DESCRIPTOR_ID)
                .expect("heap has room for a small object")
                .as_ptr()
        });
        for (index, payload) in payloads.into_iter().enumerate() {
            // SAFETY: each object was just allocated with this payload and is
            // followed by its guard, inside the heap.
            unsafe {
                assert_eq!(
                    read_obj_size(objects[index]) as usize,
                    OBJECT_HEADER_SIZE + payload
                );
                let guard_bytes =
                    std::slice::from_raw_parts(objects[index].add(payload), heap_guard.size());
                assert_eq!(guard_bytes, heap_guard.bytes());
            }
            if let Some(next) = objects.get(index + 1) {
                let distance = *next as usize - objects[index] as usize;
                assert_eq!(distance, OBJECT_HEADER_SIZE + payload + heap_guard.size());
            }
        }
        check_heap_guards(&heap).expect("every guard is intact");

        // An object of a header alone cannot hold a forwarding pointer, and
        // the room made for guards assumes 16 bytes at least.
        let Err(AllocationError::RuntimeError(RuntimeError::InvariantViolation(
            RuntimeInvariantViolation::Unreachable(message),
        ))) = heap_alloc(&mut heap, OBJECT_HEADER_SIZE, TRIVIAL_DESCRIPTOR_ID)
        else {
            panic!("an 8-byte object is not an invariant violation");
        };
        assert!(message.contains("smaller than 16"), "{message}");

        // Only the second object stays live, through a root.
        let roots = RootPool::new();
        // SAFETY: the object is live in `heap`.
        let live = unsafe { roots.root_object(objects[1]) };
        collect_with_roots(&mut heap, &guard, &roots).expect("the collection succeeds");
        assert_eq!(heap.used(), OBJECT_HEADER_SIZE + 24 + heap_guard.size());
        check_heap_guards(&heap).expect("the copy has its guard");

        // SAFETY: the guard of the live copy lies in the heap.
        unsafe { *live.ptr().add(24 + 1) ^= 0xFF };
        let err = check_heap_guards(&heap).expect_err("the guard changed");
        let Some(RuntimeError::InvariantViolation(RuntimeInvariantViolation::Unreachable(message))) =
            err.downcast_ref::<RuntimeError>()
        else {
            panic!("not an invariant violation: {err:?}");
        };
        assert!(
            message.starts_with(
                "heap guard after the object at buffer offset 0 (size 32) changed at guard byte 1:"
            ),
            "{message}"
        );

        // A collection checks the guards before it moves anything: it fails
        // and leaves the heap and the root as they were.
        let (buffer, used, root, gc_count) =
            (heap.buffer.as_ptr(), heap.used(), live.ptr(), heap.gc_count);
        collect_with_roots(&mut heap, &guard, &roots).expect_err("the guard changed");
        assert_eq!(
            (heap.buffer.as_ptr(), heap.used(), live.ptr(), heap.gc_count),
            (buffer, used, root, gc_count)
        );
    }

    #[test]
    fn evacuation_shrinks_to_what_the_session_allocated() {
        const GARBAGE_COUNT: usize = 64;
        const GARBAGE_PAYLOAD: usize = 4096;
        const LIVE_PAYLOAD: usize = 16;
        const SENTINEL: u64 = 0x0102_0304_0506_0708;

        let mut tables = DescriptorAndLayoutTables::default();
        let garbage_id = tables.descriptors.push(
            ObjectDescriptor::new_struct(GARBAGE_PAYLOAD as u32, PointerMap::empty())
                .expect("valid descriptor"),
        );
        let live_id = tables.descriptors.push(
            ObjectDescriptor::new_struct(LIVE_PAYLOAD as u32, PointerMap::empty())
                .expect("valid descriptor"),
        );

        let mut heap = Heap::new(DEFAULT_HEAP_SIZE);
        for _ in 0..GARBAGE_COUNT {
            heap.alloc_object(OBJECT_HEADER_SIZE + GARBAGE_PAYLOAD, garbage_id)
                .expect("heap has room for the garbage");
        }
        let live = heap
            .alloc_object(OBJECT_HEADER_SIZE + LIVE_PAYLOAD, live_id)
            .expect("heap has room for the live object");
        // SAFETY: the object was just allocated with a 16-byte payload.
        unsafe { write_u64(live.as_ptr(), 0usize, SENTINEL) };

        let key = test_key();
        let mut rws = ResourceReadWriteSet::new();
        rws.move_to(&NoResourceProvider, &key, None, live)
            .expect("the resource does not exist yet");

        let to_space = MemoryRegion::new_zeroed(heap.used().max(MAX_ALIGN));
        let evacuated =
            evacuate_session_roots(&heap, to_space, &tables, &mut rws, &NativeExtensions::new())
                .expect("evacuation succeeds");

        // The copy is sized to what the session allocated, garbage included,
        // but only the live object is copied into it.
        assert_eq!(evacuated.capacity(), heap.used());
        assert!(evacuated.capacity() < heap.capacity());
        assert_eq!(
            evacuated.used(),
            align_max(OBJECT_HEADER_SIZE + LIVE_PAYLOAD)
        );

        let (_, class, _) = rws
            .writes_unordered()
            .next()
            .expect("the resource is a write");
        let WriteClass::Creation { ptr: moved, .. } = class else {
            panic!("a `move_to` of a fresh resource is a creation");
        };
        assert_ne!(moved, live);
        // SAFETY: the write now points at the copy in the evacuated heap.
        assert_eq!(unsafe { read_u64(moved.as_ptr(), 0usize) }, SENTINEL);
    }
}

#[cfg(test)]
mod segmented_arena_tests {
    use super::*;

    const PAYLOAD: usize = SEGMENT_BYTES / 2;

    fn alloc_in_heap(heap: &mut Heap, payload: usize) -> VMResult<NonNull<u8>> {
        heap.alloc_object(OBJECT_HEADER_SIZE + payload, DescriptorId(0))
    }

    fn alloc(arena: &SegmentedArena, payload: usize) -> Option<NonNull<u8>> {
        arena
            .alloc_in(|heap| alloc_in_heap(heap, payload))
            .map(|(ptr, _)| ptr)
            .ok()
    }

    /// Leaves the arena's newest segment without room for another `PAYLOAD`.
    fn fill_newest_segment(arena: &SegmentedArena) {
        // The arena starts empty, so allocate once to bring a segment into
        // existence before filling it.
        alloc(arena, PAYLOAD).expect("A fresh arena serves the first allocation");
        let segment = arena.segments.borrow().last().unwrap().clone();
        while alloc_in_heap(&mut segment.heap.borrow_mut(), PAYLOAD).is_ok() {}
    }

    #[test]
    fn a_fresh_arena_reserves_nothing() {
        assert!(SegmentedArena::new().segments.borrow().is_empty());
    }

    #[test]
    fn grows_past_a_full_segment() {
        let arena = SegmentedArena::new();
        fill_newest_segment(&arena);
        assert!(alloc(&arena, PAYLOAD).is_some());
        assert_eq!(arena.segments.borrow().len(), 2);
    }

    #[test]
    fn success_does_not_depend_on_prior_allocations() {
        // The point of growing: the same value must be admissible no matter how
        // full the arena was, or two Block-STM schedules could disagree on
        // whether it can be read.
        let fresh = SegmentedArena::new();
        assert!(alloc(&fresh, PAYLOAD).is_some());

        let used = SegmentedArena::new();
        fill_newest_segment(&used);
        assert!(alloc(&used, PAYLOAD).is_some());
    }

    #[test]
    fn value_larger_than_a_segment_is_rejected() {
        let arena = SegmentedArena::new();
        alloc(&arena, PAYLOAD).expect("A fresh arena serves the first allocation");
        assert!(alloc(&arena, SEGMENT_BYTES + 1).is_none());
        assert_eq!(arena.segments.borrow().len(), 1);
    }
}
