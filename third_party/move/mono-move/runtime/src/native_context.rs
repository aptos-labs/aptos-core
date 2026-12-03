// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Concrete native-function types used by the production VM.
//!
//! These are internal to the VM; native functions depend only on the
//! [`NativeContext`] trait, never on these types directly.

use crate::{
    error::{RuntimeError, RuntimeInvariantViolation},
    global_storage::{EntryPtr, ResourceReadWriteSet},
    heap::{
        alloc_obj, alloc_or_gc, alloc_vec, deep_copy_batch_or_gc, deep_copy_or_gc,
        deserialize_or_gc, for_each_pointer_slot, heap_alloc, is_heap_ptr, poison_dead_elements,
        realloc_vec, Heap, TopFrame, TraceScratch,
    },
    interpreter::{frame_module, saved_return_pc, walk_callers},
    memory::{
        read_descriptor, read_obj_size, read_ptr, read_vec_len, write_closure_func_ref_and_mask,
        write_enum_tag, write_ptr, write_u64, MemoryRegion,
    },
    types::{META_SAVED_FP_OFFSET, META_SAVED_FUNC_PTR_OFFSET, VEC_DATA_OFFSET, VEC_LENGTH_OFFSET},
};
use mono_move_core::{
    borrow_cell,
    interner::{view_module_id, InternedFunctionRef, InternedIdentifier, InternedModuleId},
    native::{
        native_invariant_violation, Boxed, Dispatch, FunctionResolutionError, NativeABI,
        NativeContext, NativeContextFamily, NativeExtension, NativeExtensions, NativeFunction,
        NativeIdx, NativeName, NativeResolver, ObjectHandle, Opaque, Ref, RootPool, TableHandle,
        VMValue, Vector,
    },
    storage::resource_provider::InMemoryStorageKey,
    types::{view_name, view_type_list, InternedType, InternedTypeList},
    ClosureFuncRef, DescriptorId, DescriptorProvider, ExecutionErrorKind, FormatOptions, Function,
    Interner, LayoutKind, LayoutProvider, MicroOp, ObjectDescriptorInner, ResourceProvider,
    VMInternalError, VMResult, CLOSURE_DESCRIPTOR_ID, ENUM_DATA_OFFSET, FRAME_METADATA_SIZE,
    OBJECT_HEADER_SIZE, POINTER_VEC_DESCRIPTOR_ID, TRIVIAL_DESCRIPTOR_ID,
};
use mono_move_global_context::ExecutionGuard;
use move_core_types::{
    account_address::AccountAddress, function::ClosureMask, identifier::IdentStr,
};
use shared_dsa::{UnorderedMap, UnorderedSet};
use std::{
    cell::{Cell, RefMut, UnsafeCell},
    cmp::Ordering,
    mem::MaybeUninit,
    ptr::NonNull,
};

/// The loader access a native call needs, with the loader's own lifetimes
/// erased.
///
/// [`ProductionNativeContext`] carries a single lifetime parameter, so it
/// cannot name a `&mut ModuleReadSet<'guard>` or a `&mut GasMeter<'guard>`:
/// `&mut T` is invariant in `T`, and `'guard` strictly outlives any borrow
/// taken at the dispatch site. A trait object hides `'guard` and restores the
/// variance.
pub trait LoaderAccess {
    /// The resource-group container `ty` belongs to, or [`None`] if it lives in
    /// its own storage slot.
    fn resource_group_of(&self, ty: InternedType) -> VMResult<Option<InternedType>>;

    /// Resolves `module_id::func_name` at the function type `expected_ty` into
    /// the symbolic identity of the instantiation to call, charging the
    /// transaction's gas meter for the loads.
    fn resolve_function(
        &self,
        module_id: InternedModuleId,
        func_name: &IdentStr,
        expected_ty: InternedType,
    ) -> VMResult<Result<InternedFunctionRef, FunctionResolutionError>>;
}

/// Concrete [`NativeContext`] used by the production runtime.
///
/// Constructed inline by the interpreter at the dispatch site (one instance per
/// native call) and exposed to native functions only through the
/// [`NativeContext`] trait.
///
/// # Interior mutability & safety invariants
///
/// Trait methods take `&self`, so `heap` and `rws` sit in
/// `UnsafeCell<&mut _>` fields and a method reborrows what it needs with
/// `borrow_cell!(let x = unsafe { &mut **self.<field>.get() })`. The macro
/// ties the reborrow to a local, so the compiler stops it from leaving the
/// method. The borrow checker cannot see anything else about these reborrows,
/// so the implementation MUST uphold these invariants itself:
///  - **At most one** reborrow of a field is live at any time. A method
///    reborrows a field at most once, and while it holds the reborrow it runs
///    nothing that could reborrow the same field: if a callee needs the field,
///    it is passed in from the caller. In other words, no re-entrancy, whether
///    through another method of this type or through code that was handed
///    `self`.
///  - A reborrow never outlives the method that made it: nothing returns or
///    stores one. Natives only ever get pool handles. (`borrow_cell!` makes
///    the compiler enforce this.)
///  - Exclusivity against the rest of the interpreter is not a manual burden:
///    access to other VM components are passed in as `&mut T`, allowing us to have
///    exclusive access to those here.
///
/// This type is opted in to the `unsafe_cell_reborrow` lint, which checks a
/// conservative version of the first invariant on every change, and that
/// every reborrow goes through `borrow_cell!`. The exact
/// rules, what they guarantee and what they leave to review are in
/// `devtools/lints/docs/unsafe_cell_reborrow.md`.
pub struct ProductionNativeContext<'a> {
    /// ABI of the native being invoked, describing the native's frame layout.
    abi: &'a NativeABI,
    /// Type arguments to the native.
    ty_args: &'a [InternedType],
    /// The worker's execution guard: object descriptors and value layouts for
    /// natives driven by their types, and the memory regions any GC the native
    /// triggers needs.
    guard: &'a ExecutionGuard<'a>,
    /// Start of the native's slot region within the caller's frame. Args are
    /// read and returns written here, within the ABI-verified bounds.
    frame_ptr: *mut u8,
    /// The VM's heap -- used by the natives to allocate new heap objects.
    heap: UnsafeCell<&'a mut Heap>,
    /// The transaction's read write set -- provides global storage access.
    rws: UnsafeCell<&'a mut ResourceReadWriteSet>,
    /// Resource provider backing global-storage reads on a read-set cache miss.
    resource_provider: &'a dyn ResourceProvider,
    /// Loader and module read-set access, for natives whose behaviour depends
    /// on a module's declarations.
    loader: &'a dyn LoaderAccess,
    /// Per-transaction native extensions, shared across native calls. Only ever
    /// borrowed shared — each extension's own [`RefCell`](std::cell::RefCell)
    /// provides the interior mutability.
    extensions: &'a NativeExtensions,
    /// GC roots backing the references and heap objects the native holds.
    pool: RootPool,
    /// Set after the first [`Self::set_return`]; blocks further `arg` /
    /// allocation calls.
    returns_started: Cell<bool>,
    /// The VM stack, walked to render stack traces. Set iff the VM runs in
    /// debug mode (see [`crate::InterpreterOptions::enable_debugging`]).
    debug_stack: Option<&'a MemoryRegion>,
}

impl<'a> ProductionNativeContext<'a> {
    // TODO(cleanup): revisit this lint.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        frame_ptr: *mut u8,
        abi: &'a NativeABI,
        ty_args: &'a [InternedType],
        guard: &'a ExecutionGuard<'a>,
        resource_provider: &'a dyn ResourceProvider,
        loader: &'a dyn LoaderAccess,
        heap: &'a mut Heap,
        rws: &'a mut ResourceReadWriteSet,
        extensions: &'a NativeExtensions,
        debug_stack: Option<&'a MemoryRegion>,
    ) -> Self {
        Self {
            abi,
            ty_args,
            guard,
            resource_provider,
            loader,
            frame_ptr,
            heap: UnsafeCell::new(heap),
            rws: UnsafeCell::new(rws),
            extensions,
            pool: RootPool::new(),
            returns_started: Cell::new(false),
            debug_stack,
        }
    }

    /// The frame pointer of the Move function calling this native.
    fn caller_fp(&self) -> *mut u8 {
        // SAFETY: native dispatch wrote this native's frame metadata by the
        // call protocol; its saved FP names the live frame of the caller.
        unsafe {
            read_ptr(
                self.frame_ptr.sub(FRAME_METADATA_SIZE),
                META_SAVED_FP_OFFSET,
            )
        }
    }

    /// The caller of the Move function invoking this native, and its saved return PC.
    fn caller_frame(&self) -> Option<(&Function, usize)> {
        let caller_fp = self.caller_fp();
        // SAFETY: Move calls write these metadata fields. The caller frame's saved
        // function is either null (entry) or an arena-owned function that remains
        // alive throughout execution.
        unsafe {
            let metadata = caller_fp.sub(FRAME_METADATA_SIZE);
            let caller =
                (read_ptr(metadata, META_SAVED_FUNC_PTR_OFFSET) as *const Function).as_ref()?;
            let (return_pc, _) = saved_return_pc(caller_fp);
            Some((caller, return_pc))
        }
    }

    /// Allocates an uninitialized object of `size` bytes, collecting garbage
    /// first if the heap is full. The result is not rooted: the caller must
    /// initialize and root it before anything else can allocate.
    fn alloc_object(&self, size: usize, descriptor: DescriptorId) -> VMResult<*mut u8> {
        // SAFETY: heap and rws are distinct fields (see the aliasing rule).
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        alloc_or_gc(
            heap,
            self.guard,
            rws,
            &self.pool,
            self.extensions,
            self.frame_ptr,
            TopFrame::Native(self.abi),
            |h| heap_alloc(h, size, descriptor),
        )
    }

    /// Borrows the read-write set entry at `storage_key`, rooting a reference
    /// to it for the rest of the call. Returns `None` if the entry does not
    /// exist.
    fn borrow_entry(
        &self,
        storage_key: &InMemoryStorageKey,
        group: Option<InternedType>,
        mutable: bool,
    ) -> VMResult<Option<Ref<'_, Opaque>>> {
        // SAFETY: `rws` is reborrowed exclusively here; no other borrow is live.
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        let ptr = if mutable {
            match rws.try_borrow_global_mut(self.resource_provider, storage_key, group) {
                Ok(EntryPtr::Writable(ptr)) => ptr,
                Ok(EntryPtr::NonWritable(ptr)) => {
                    // Copy-on-write: an external or stale value must be copied
                    // into the local heap before it can be mutated.
                    borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
                    // SAFETY: `ptr` is a live object (provider- or older-epoch-owned).
                    let copied = unsafe {
                        deep_copy_or_gc(
                            heap,
                            self.guard,
                            rws,
                            &self.pool,
                            self.extensions,
                            self.frame_ptr,
                            TopFrame::Native(self.abi),
                            ptr,
                        )
                    }?;
                    rws.commit_borrow_global_mut(storage_key, copied);
                    copied
                },
                Err(RuntimeError::ResourceDoesNotExist { .. }) => return Ok(None),
                Err(e) => return Err(e.into()),
            }
        } else {
            match rws.borrow_global(self.resource_provider, storage_key, group) {
                Ok(ptr) => ptr,
                Err(RuntimeError::ResourceDoesNotExist { .. }) => return Ok(None),
                Err(e) => return Err(e.into()),
            }
        };
        // SAFETY: `ptr` is the live entry value; the reference points at its
        // start, so the offset is 0. The pool roots it for the rest of the call.
        let handle = unsafe { self.pool.root_reference(ptr.as_ptr(), 0) };
        Ok(Some(Ref::from_handle(handle)))
    }
}

/// Maps `InvalidOperation` to `None` for V1 parity in the BCS natives.
/// Allocation failures and invariant violations, including missing layouts,
/// propagate as VM errors.
fn rejected_as_none<T>(result: VMResult<T>) -> VMResult<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == ExecutionErrorKind::InvalidOperation => Ok(None),
        Err(e) => Err(e),
    }
}

/// Allocates a pointer-free vector of `count` elements of `elem_size` bytes,
/// copies `data` into it and roots it in `pool`. `data` must hold exactly
/// `count * elem_size` bytes and must not alias the VM heap. A zero `count`
/// yields the null vector.
///
/// Takes the context's components rather than the context: it runs while the
/// caller holds `heap` and `rws` (see the aliasing rule on
/// [`ProductionNativeContext`]).
// TODO(cleanup): bundle the allocation components into one struct.
#[allow(clippy::too_many_arguments)]
fn alloc_vector_no_pointers<'a>(
    heap: &mut Heap,
    guard: &ExecutionGuard<'_>,
    rws: &mut ResourceReadWriteSet,
    pool: &'a RootPool,
    extensions: &NativeExtensions,
    frame_ptr: *mut u8,
    top_frame: TopFrame<'_>,
    elem_size: u32,
    count: u64,
    data: &[u8],
) -> VMResult<ObjectHandle<'a>> {
    if (count as usize).checked_mul(elem_size as usize) != Some(data.len()) {
        return Err(native_invariant_violation(
            "vector data length must equal count * elem_size".into(),
        ));
    }
    if count == 0 {
        // TODO(correctness): audit empty <=> null vector invariant
        // SAFETY: passing `null` is always safe.
        return Ok(unsafe { pool.root_object(std::ptr::null_mut()) });
    }
    // A heap-aliasing `data` would be invalidated by the GC `alloc_vec` may
    // trigger, before the copy below.
    if is_heap_ptr(heap, data.as_ptr()) {
        return Err(native_invariant_violation(
            "vector data must not alias the VM heap".into(),
        ));
    }
    // Pointer-free elements, so the vector uses the trivial descriptor.
    let ptr = alloc_vec(
        heap,
        guard,
        rws,
        pool,
        extensions,
        frame_ptr,
        top_frame,
        TRIVIAL_DESCRIPTOR_ID,
        elem_size,
        count,
    )?;
    // SAFETY: `ptr` is a fresh vector with room for `count` elements; no GC
    // runs between here and these writes, so the raw pointer is valid.
    unsafe {
        write_u64(ptr, VEC_LENGTH_OFFSET, count);
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.add(VEC_DATA_OFFSET), data.len());
    }
    // Root it so it survives later allocations and is GC-relocated.
    // SAFETY: `ptr` is the data pointer of the freshly allocated vector.
    Ok(unsafe { pool.root_object(ptr) })
}

/// Allocates an uninitialized value buffer, rejecting zero sizes because
/// [`MemoryRegion`] requires a nonempty allocation.
fn value_region(size: usize) -> VMResult<MemoryRegion> {
    if size == 0 {
        return Err(native_invariant_violation("zero-sized value".into()));
    }
    Ok(MemoryRegion::new_uninit(size))
}

impl NativeContext for ProductionNativeContext<'_> {
    fn num_args(&self) -> usize {
        self.abi.args().len()
    }

    unsafe fn arg<'a, T: VMValue<'a>>(&'a self, i: usize) -> VMResult<T> {
        if self.returns_started.get() {
            return Err(native_invariant_violation(format!(
                "arg({}) called after a return value was written",
                i,
            )));
        }
        let slot = self.abi.args().get(i).copied().ok_or_else(|| {
            native_invariant_violation(format!(
                "arg index {} out of bounds (num_args={})",
                i,
                self.abi.args().len(),
            ))
        })?;
        if T::FRAME_SLOT_SIZE as u32 != slot.size {
            return Err(native_invariant_violation(format!(
                "VMValue size mismatch: ABI says {} bytes for arg {}, T::FRAME_SLOT_SIZE is {}",
                slot.size,
                i,
                T::FRAME_SLOT_SIZE,
            )));
        }
        // SAFETY: the ABI was verified at module load to keep slot.offset+slot.size
        // inside the native's slot region; the interpreter sets `frame_ptr` to the
        // base of that region. Referenced/allocated memory is rooted in `pool`.
        //
        // `T` is responsible for the correctness of its own `read_from_frame` impl.
        Ok(unsafe { T::read_from_frame(&self.pool, self.frame_ptr, slot.offset as usize) })
    }

    fn num_returns(&self) -> usize {
        self.abi.returns().len()
    }

    fn return_size(&self, i: usize) -> VMResult<usize> {
        self.abi
            .returns()
            .get(i)
            .map(|slot| slot.size as usize)
            .ok_or_else(|| {
                native_invariant_violation(format!(
                    "return index {} out of bounds (num_returns={})",
                    i,
                    self.abi.returns().len(),
                ))
            })
    }

    unsafe fn set_return<'a, T: VMValue<'a>>(&'a self, i: usize, value: T) -> VMResult<()> {
        let slot = self.abi.returns().get(i).copied().ok_or_else(|| {
            native_invariant_violation(format!(
                "return index {} out of bounds (num_returns={})",
                i,
                self.abi.returns().len(),
            ))
        })?;
        if T::FRAME_SLOT_SIZE as u32 != slot.size {
            return Err(native_invariant_violation(format!(
                "VMValue size mismatch: ABI says {} bytes for return {}, T::FRAME_SLOT_SIZE is {}",
                slot.size,
                i,
                T::FRAME_SLOT_SIZE,
            )));
        }
        // SAFETY: same as `arg`, frame_ptr & offset guaranteed by the interpreter and verified
        // by the ABI. `T` is responsible for the correctness of its own `write_to_frame` impl.
        unsafe { value.write_to_frame(self.frame_ptr, slot.offset as usize) };
        self.returns_started.set(true);
        Ok(())
    }

    unsafe fn set_return_raw(&self, i: usize, bytes: &[MaybeUninit<u8>]) -> VMResult<()> {
        let slot = self.abi.returns().get(i).copied().ok_or_else(|| {
            native_invariant_violation(format!(
                "return index {} out of bounds (num_returns={})",
                i,
                self.abi.returns().len(),
            ))
        })?;
        if bytes.len() != slot.size as usize {
            return Err(native_invariant_violation(format!(
                "set_return_raw: return slot {} is {} bytes but got {}",
                i,
                slot.size,
                bytes.len(),
            )));
        }
        // SAFETY: the ABI keeps `[offset, offset + size)` within the frame, and
        // the length check makes the copy in-bounds. `bytes` is a valid
        // representation of the slot's type, per this method's contract.
        //
        // TODO(correctness): `bytes` must NOT alias the return slot it is written to.
        // This is currently ensured by the `return_started` flag and the absence
        // of value types that reference the frame.
        // Re-audit this if new value APIs are added.
        unsafe {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr().cast::<u8>(),
                self.frame_ptr.add(slot.offset as usize),
                bytes.len(),
            );
        }
        self.returns_started.set(true);
        Ok(())
    }

    fn num_ty_args(&self) -> usize {
        self.ty_args.len()
    }

    fn ty_arg(&self, i: usize) -> VMResult<InternedType> {
        self.ty_args.get(i).copied().ok_or_else(|| {
            native_invariant_violation(format!(
                "ty_arg index {} out of bounds (num_ty_args={})",
                i,
                self.ty_args.len(),
            ))
        })
    }

    fn value_size(&self, ty: InternedType) -> VMResult<u32> {
        self.guard
            .size_and_align(ty)
            .map(|(size, _)| size)
            .ok_or_else(|| {
                native_invariant_violation("value_size: type has no known layout".into())
            })
    }

    fn arg_raw(&self, i: usize) -> VMResult<MemoryRegion> {
        if self.returns_started.get() {
            return Err(native_invariant_violation(format!(
                "arg_raw({i}) called after a return value was written",
            )));
        }
        let slot = self.abi.args().get(i).copied().ok_or_else(|| {
            native_invariant_violation(format!(
                "arg index {} out of bounds (num_args={})",
                i,
                self.abi.args().len(),
            ))
        })?;
        let region = value_region(slot.size as usize)?;
        // SAFETY: the ABI bounds the source range to the frame. The destination
        // is a fresh allocation of the same size, so the ranges do not overlap.
        // `copy_nonoverlapping` preserves pointer provenance and uninitialized
        // padding.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.frame_ptr.add(slot.offset as usize),
                region.as_ptr(),
                region.len(),
            )
        };
        Ok(region)
    }

    fn arg_ptr_offsets(&self, i: usize) -> VMResult<Vec<u32>> {
        let slot = self.abi.args().get(i).copied().ok_or_else(|| {
            native_invariant_violation(format!(
                "arg index {} out of bounds (num_args={})",
                i,
                self.abi.args().len(),
            ))
        })?;
        // The well-formedness checker ensures each map entry fits in one argument.
        // A slot's starting offset identifies its argument. Subtracting `start`
        // makes the offset relative to the argument's `arg_raw` copy.
        let start = slot.offset;
        let end = start.saturating_add(slot.size);
        let mut offsets = Vec::new();
        self.abi
            .pointers()
            .flatten_into(self.guard, &mut Vec::new(), &mut offsets)
            .map_err(RuntimeError::from)?;
        offsets.retain(|offset| (start..end).contains(offset));
        for offset in &mut offsets {
            *offset -= start;
        }
        // Flattening visits direct slots first, so the combined offsets may be out
        // of order.
        offsets.sort_unstable();
        for &off in &offsets {
            let fits = off
                .checked_add(size_of::<*mut u8>() as u32)
                .is_some_and(|end| end <= slot.size);
            if !fits || !off.is_multiple_of(align_of::<*mut u8>() as u32) {
                return Err(native_invariant_violation(format!(
                    "arg {i}: heap-pointer offset {off} is not a pointer slot of the {}-byte arg",
                    slot.size,
                )));
            }
        }
        Ok(offsets)
    }

    fn caller_module(&self) -> Option<InternedModuleId> {
        self.caller_frame().map(|(caller, _)| caller.module_id())
    }

    fn direct_caller_module(&self) -> Option<InternedModuleId> {
        let (caller, return_pc) = self.caller_frame()?;
        let call_pc = return_pc.checked_sub(1)?;
        // Only statically named Move calls count; function values use
        // `CallClosure`. The saved return PC is one past the calling op.
        let call_op = caller.code.ops().get(call_pc)?;
        if matches!(
            call_op,
            MicroOp::CallByName { .. }
                | MicroOp::CallByNameExempt { .. }
                | MicroOp::CallByPtr { .. }
                | MicroOp::CallByPtrExempt { .. }
        ) {
            Some(caller.module_id())
        } else {
            None
        }
    }

    fn new_byte_vector_vector<'a>(
        &'a self,
        items: &[&[u8]],
    ) -> VMResult<Vector<'a, Vector<'a, u8>>> {
        if self.returns_started.get() {
            return Err(native_invariant_violation(
                "new_byte_vector_vector called after a return value was written".into(),
            ));
        }
        if items.is_empty() {
            // TODO(correctness): audit empty <=> null vector invariant
            // SAFETY: passing `null` is always safe.
            let handle = unsafe { self.pool.root_object(std::ptr::null_mut()) };
            return Ok(Vector::from_handle(handle));
        }

        // SAFETY: one reborrow of each cell, released with this call. Every
        // allocation below goes through these two bindings, so the borrow
        // checker sees all of them, and nothing calls back into this context
        // (see the type-level aliasing rule).
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        // Allocate the elements first. Each is rooted, so the GC that a later
        // element's allocation may trigger relocates the earlier ones.
        let mut inner = Vec::with_capacity(items.len());
        for bytes in items {
            inner.push(alloc_vector_no_pointers(
                heap,
                self.guard,
                rws,
                &self.pool,
                self.extensions,
                self.frame_ptr,
                TopFrame::Native(self.abi),
                1,
                bytes.len() as u64,
                bytes,
            )?);
        }
        let ptr = alloc_vec(
            heap,
            self.guard,
            rws,
            &self.pool,
            self.extensions,
            self.frame_ptr,
            TopFrame::Native(self.abi),
            POINTER_VEC_DESCRIPTOR_ID,
            8,
            inner.len() as u64,
        )?;
        // `ptr` stays unrooted until `root_object` below, so a GC before the
        // writes would relocate the object without updating `ptr` and the
        // writes would land in from-space. The element pointers are read after
        // `alloc_vec`, so they account for any relocation it caused.
        //
        // SAFETY: `ptr` is a fresh vector with room for `inner.len()` 8-byte
        // elements, and nothing allocates between here and these writes.
        unsafe {
            write_u64(ptr, VEC_LENGTH_OFFSET, inner.len() as u64);
            for (i, elem) in inner.iter().enumerate() {
                write_ptr(ptr, VEC_DATA_OFFSET + i * 8, elem.ptr());
            }
        }
        // SAFETY: `ptr` is the data pointer of the freshly allocated vector.
        Ok(Vector::from_handle(unsafe { self.pool.root_object(ptr) }))
    }

    fn new_vector_no_pointers<'a>(
        &'a self,
        elem_size: u32,
        count: u64,
        data: &[u8],
    ) -> VMResult<Vector<'a, Opaque>> {
        if self.returns_started.get() {
            return Err(native_invariant_violation(
                "new_vector_no_pointers called after a return value was written".into(),
            ));
        }
        // SAFETY: one reborrow of each cell, released with this call; the
        // helper takes the components and calls nothing on this context (see
        // the type-level aliasing rule).
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        let handle = alloc_vector_no_pointers(
            heap,
            self.guard,
            rws,
            &self.pool,
            self.extensions,
            self.frame_ptr,
            TopFrame::Native(self.abi),
            elem_size,
            count,
            data,
        )?;
        Ok(Vector::from_handle(handle))
    }

    fn new_vector<'a>(
        &'a self,
        descriptor: DescriptorId,
        elem_size: u32,
        count: u64,
    ) -> VMResult<Vector<'a, Opaque>> {
        if self.returns_started.get() {
            return Err(native_invariant_violation(
                "new_vector called after a return value was written".into(),
            ));
        }
        // The descriptor is what the GC traces the object by, so anything but a
        // matching vector descriptor would walk the payload at the wrong
        // offsets. `Trivial` is the pointer-free element case.
        let desc = self
            .guard
            .descriptor(descriptor)
            .ok_or_else(|| native_invariant_violation("new_vector: unknown descriptor".into()))?;
        match desc.inner() {
            ObjectDescriptorInner::Trivial => {},
            ObjectDescriptorInner::Vector {
                elem_size: stride, ..
            } if *stride == elem_size => {},
            ObjectDescriptorInner::Vector { .. }
            | ObjectDescriptorInner::Struct { .. }
            | ObjectDescriptorInner::Enum { .. }
            | ObjectDescriptorInner::Closure
            | ObjectDescriptorInner::CapturedData { .. } => {
                return Err(native_invariant_violation(
                    "new_vector: not a vector descriptor of this element size".into(),
                ))
            },
        }
        if count == 0 {
            // TODO(correctness): audit empty <=> null vector invariant
            // SAFETY: passing `null` is always safe.
            let handle = unsafe { self.pool.root_object(std::ptr::null_mut()) };
            return Ok(Vector::from_handle(handle));
        }

        // SAFETY: `heap` and `rws` are distinct fields, so reborrowing both
        // through `&self` at once is sound — at most one `&mut` per field is
        // live (see the type-level aliasing rule).
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        let ptr = alloc_vec(
            heap,
            self.guard,
            rws,
            &self.pool,
            self.extensions,
            self.frame_ptr,
            TopFrame::Native(self.abi),
            descriptor,
            elem_size,
            count,
        )?;
        if heap.perturb().heap_seed().is_some() {
            // Under `heap`, the allocation leaves poison in the elements, so
            // write the zeros `new_vector` promises.
            //
            // SAFETY: `ptr` is a fresh vector with room for `count` elements of
            // `elem_size` bytes, a product the allocation checked for overflow.
            unsafe {
                std::ptr::write_bytes(
                    ptr.add(VEC_DATA_OFFSET),
                    0,
                    count as usize * elem_size as usize,
                )
            };
        }
        // Once the length is `count`, the collector can scan every element
        // before the caller fills it. Under `heap`, `write_bytes` replaces the
        // poison with zeros so all pointer fields are null. Without `heap`,
        // `heap_alloc` already zeroes the elements.
        // SAFETY: `ptr` is a fresh vector with room for `count` elements.
        unsafe { write_u64(ptr, VEC_LENGTH_OFFSET, count) };
        // SAFETY: `ptr` is the data pointer of the freshly allocated vector.
        Ok(Vector::from_handle(unsafe { self.pool.root_object(ptr) }))
    }

    unsafe fn vector_write_elements_raw_test_only(
        &self,
        vector: &Vector<'_, Opaque>,
        elem_size: u32,
        data: &[MaybeUninit<u8>],
    ) -> VMResult<()> {
        if self.returns_started.get() {
            return Err(native_invariant_violation(
                "vector_write_elements_raw_test_only called after a return value was written"
                    .into(),
            ));
        }
        if (vector.len() as usize).checked_mul(elem_size as usize) != Some(data.len()) {
            return Err(native_invariant_violation(
                "vector_write_elements_raw_test_only: data length must equal len * elem_size"
                    .into(),
            ));
        }
        let ptr = vector.ptr();
        if ptr.is_null() {
            return Ok(());
        }

        // SAFETY: `ptr` is a live object, so its header names its descriptor.
        let descriptor = DescriptorId(unsafe { read_descriptor(ptr) });
        let desc = self.guard.descriptor(descriptor).ok_or_else(|| {
            native_invariant_violation(
                "vector_write_elements_raw_test_only: unknown descriptor".into(),
            )
        })?;
        match desc.inner() {
            // A pointer-free element type publishes as the trivial descriptor:
            // nothing to patch, so the copy alone makes the value independent.
            ObjectDescriptorInner::Trivial => {},
            ObjectDescriptorInner::Vector {
                elem_size: stride, ..
            } => {
                if *stride != elem_size {
                    return Err(native_invariant_violation(
                        "vector_write_elements_raw_test_only: descriptor element size does not match".into(),
                    ));
                }
            },
            ObjectDescriptorInner::Struct { .. }
            | ObjectDescriptorInner::Enum { .. }
            | ObjectDescriptorInner::Closure
            | ObjectDescriptorInner::CapturedData { .. } => {
                return Err(native_invariant_violation(
                    "vector_write_elements_raw_test_only: not a vector descriptor".into(),
                ))
            },
        };

        // SAFETY: as above; the header records the object's total size.
        let capacity = (unsafe { read_obj_size(ptr) } as usize)
            .saturating_sub(OBJECT_HEADER_SIZE + VEC_DATA_OFFSET);
        if data.len() > capacity {
            return Err(native_invariant_violation(
                "vector_write_elements_raw_test_only: data does not fit the vector".into(),
            ));
        }

        // SAFETY: `heap` and `rws` are distinct fields (see the aliasing rule).
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        // A heap-aliasing `data` would be invalidated by the GC the deep copies
        // below may trigger.
        let src = data.as_ptr().cast::<u8>();
        if is_heap_ptr(heap, src) {
            return Err(native_invariant_violation(
                "vector_write_elements_raw_test_only: data must not alias the VM heap".into(),
            ));
        }
        // SAFETY: bounded by `capacity` above, and `data` does not alias the
        // heap.
        unsafe { std::ptr::copy_nonoverlapping(src, ptr.add(VEC_DATA_OFFSET), data.len()) };

        // The elements now share whatever objects `data` pointed at. Replace
        // each shared pointer with a deep copy, as `MicroOp::DeepCopyHeapPtrs`
        // does for a frame.
        let mut slots = vec![];
        let mut sources = vec![];
        let collect_slot = |at: usize| -> Result<(), RuntimeError> {
            // SAFETY: the descriptor says this slot holds a heap pointer.
            if let Some(src) = NonNull::new(unsafe { read_ptr(ptr, at) }) {
                slots.push(at);
                sources.push(src);
            }
            Ok(())
        };
        // SAFETY: `ptr` is a live vector object whose header names `desc`, and
        // its elements, just written from `data`, are valid values of the
        // element type by this function's contract.
        unsafe {
            for_each_pointer_slot(
                desc,
                self.guard,
                ptr,
                &mut TraceScratch::default(),
                collect_slot,
            )
        }
        .map_err(VMInternalError::new)?;
        // SAFETY: by this function's contract every pointer in `data` is a live
        // object, and the copy above did not change that.
        let copies = unsafe {
            deep_copy_batch_or_gc(
                heap,
                self.guard,
                rws,
                &self.pool,
                self.extensions,
                self.frame_ptr,
                TopFrame::Native(self.abi),
                &sources,
            )
        }?;
        for (at, copy) in slots.into_iter().zip(copies) {
            // SAFETY: the vector is rooted, so re-reading its base picks up any
            // relocation the batch caused.
            unsafe { write_ptr(vector.ptr(), at, copy.as_ptr()) };
        }
        Ok(())
    }

    unsafe fn vector_move_range(
        &self,
        from: &Ref<'_, Opaque>,
        removal_position: u64,
        length: u64,
        to: &Ref<'_, Opaque>,
        insert_position: u64,
        elem_ty: InternedType,
    ) -> VMResult<bool> {
        let elem_size = self.value_size(elem_ty)? as usize;

        // Vector pointers behind the rooted references (null when empty); re-read
        // after the grow, the only point a GC can relocate them.
        // SAFETY: the references hold `vector<elem_ty>` pointers.
        let mut from_ptr = unsafe { read_ptr(from.ptr(), 0usize) };
        let mut to_ptr = unsafe { read_ptr(to.ptr(), 0usize) };

        // Reject aliasing before any other work -- a defensive measure against
        // bytecode verifier bugs. The null guard is required to avoid a false positive
        // on two empty (null) vectors.
        if !from_ptr.is_null() && from_ptr == to_ptr {
            return Err(native_invariant_violation(
                "vector_move_range: `from` and `to` alias the same vector".into(),
            ));
        }

        // Check the removal range and insert position are in bounds. Phrased with
        // subtraction rather than `removal_position + length` to avoid overflow on
        // the user-supplied u64s; short-circuiting keeps `from_len - removal_position`
        // from underflowing.
        let from_len = unsafe { read_vec_len(from_ptr) };
        let to_len = unsafe { read_vec_len(to_ptr) };

        if removal_position > from_len
            || length > from_len - removal_position
            || insert_position > to_len
        {
            return Ok(false);
        }
        if length == 0 {
            return Ok(true);
        }

        // Grow the `to` vector when it can't hold the inserted elements.
        let required = to_len + length;
        let to_cap = if to_ptr.is_null() {
            0
        } else {
            // SAFETY: `to_ptr` is a live vector object.
            let total = unsafe { read_obj_size(to_ptr) } as usize;
            ((total - OBJECT_HEADER_SIZE - VEC_DATA_OFFSET) / elem_size) as u64
        };
        if required > to_cap {
            // SAFETY: distinct fields, reborrowed exclusively (the aliasing rule).
            borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
            borrow_cell!(let rws = unsafe { &mut **self.rws.get() });

            // `to` may be null (an unallocated empty vector), so take the shared
            // `vector<T>` descriptor from `from`, which is non-null here: length > 0
            // and the bounds check force `from_len >= length >= 1`.
            // SAFETY: `from_ptr` is a live `vector<elem_ty>`; `to_ptr` is null or live.
            let new_ptr = unsafe {
                realloc_vec(
                    heap,
                    self.guard,
                    rws,
                    &self.pool,
                    self.extensions,
                    self.frame_ptr,
                    TopFrame::Native(self.abi),
                    to_ptr,
                    DescriptorId(read_descriptor(from_ptr)),
                    elem_size as u32,
                    required,
                )
            }?;
            // Write the grown `to` back and re-read `from`, both current after the GC.
            // SAFETY: the rooted references yield live pointers.
            unsafe {
                write_ptr(to.ptr(), 0usize, new_ptr);
                from_ptr = read_ptr(from.ptr(), 0usize);
            }
            to_ptr = new_ptr;
        }

        let rp = removal_position as usize;
        let ip = insert_position as usize;
        let len = length as usize;
        // Open a gap in `to`, copy the range in (distinct vectors, non-overlapping),
        // then close the gap in `from`.
        // SAFETY: bounds check and grow keep every range in-allocation; no
        // allocation runs past this point.
        unsafe {
            let from_data = from_ptr.add(VEC_DATA_OFFSET);
            let to_data = to_ptr.add(VEC_DATA_OFFSET);
            std::ptr::copy(
                to_data.add(ip * elem_size),
                to_data.add((ip + len) * elem_size),
                (to_len as usize - ip) * elem_size,
            );
            std::ptr::copy_nonoverlapping(
                from_data.add(rp * elem_size),
                to_data.add(ip * elem_size),
                len * elem_size,
            );
            std::ptr::copy(
                from_data.add((rp + len) * elem_size),
                from_data.add(rp * elem_size),
                (from_len as usize - rp - len) * elem_size,
            );
            write_u64(from_ptr, VEC_LENGTH_OFFSET, from_len - length);
            write_u64(to_ptr, VEC_LENGTH_OFFSET, to_len + length);
        }
        if self.guard.perturb().heap_dead() {
            // SAFETY: distinct fields, reborrowed exclusively (the aliasing
            // rule). The source's last `length` slots lie in its capacity, and
            // closing the gap moved their elements down.
            unsafe {
                let heap = &mut **self.heap.get();
                poison_dead_elements(heap, from_ptr, from_len - length, length, elem_size as u32);
            }
        }
        Ok(true)
    }

    unsafe fn bcs_serialize_value(
        &self,
        base: *const u8,
        ty: InternedType,
    ) -> VMResult<Option<Vec<u8>>> {
        // SAFETY: forwarded from this method's contract; serialization performs
        // no VM-heap allocation, so `base` stays valid throughout.
        rejected_as_none(unsafe { crate::value_conv::bcs::serialize(self.guard, base, ty) })
    }

    unsafe fn bcs_serialized_size(
        &self,
        base: *const u8,
        ty: InternedType,
    ) -> VMResult<Option<usize>> {
        // SAFETY: forwarded from this method's contract.
        rejected_as_none(unsafe { crate::value_conv::bcs::serialized_size(self.guard, base, ty) })
    }

    fn bcs_deserialize_value(
        &self,
        ty: InternedType,
        bytes: &[u8],
    ) -> VMResult<Option<MemoryRegion>> {
        let layout = self.guard.layout_by_ty(ty).ok_or_else(|| {
            native_invariant_violation("bcs deserialize: no layout for type".into())
        })?;
        // `MemoryRegion` meets the alignment `deserialize` requires.
        let region = value_region(layout.size as usize)?;
        let dst = region.as_ptr();
        // SAFETY: heap and rws are distinct fields (see the type-level aliasing
        // rule), so reborrowing both through `&self` at once is sound.
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        // `bytes` is off-heap (the native copied it), so it survives the GC the
        // retry may run.
        // SAFETY: `dst` is `layout.size` writable, correctly aligned bytes.
        let result = unsafe {
            deserialize_or_gc(
                heap,
                self.guard,
                ty,
                bytes,
                dst,
                rws,
                &self.pool,
                self.extensions,
                self.frame_ptr,
                TopFrame::Native(self.abi),
            )
        };
        rejected_as_none(result.map(|()| region))
    }

    fn resource_exists(&self, address: AccountAddress, ty: InternedType) -> VMResult<bool> {
        // Resolved before the `rws` reborrow; the resolver reads the module
        // read-set, disjoint from the read-write set.
        let group = self.loader.resource_group_of(ty)?;

        // SAFETY: `rws` is reborrowed exclusively here; no other borrow is live.
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        let key = InMemoryStorageKey::resource(address, ty);
        Ok(rws.exists(self.resource_provider, &key, group)?)
    }

    fn resource_borrow(
        &self,
        address: AccountAddress,
        ty: InternedType,
        mutable: bool,
    ) -> VMResult<Option<Ref<'_, Opaque>>> {
        // Resolved before the `rws` reborrow; the resolver reads the module
        // read-set, disjoint from the read-write set.
        let group = self.loader.resource_group_of(ty)?;
        self.borrow_entry(&InMemoryStorageKey::resource(address, ty), group, mutable)
    }

    fn bcs_serialize_arg(&self, i: usize, ty: InternedType) -> VMResult<Vec<u8>> {
        let slot =
            self.abi.args().get(i).copied().ok_or_else(|| {
                native_invariant_violation(format!("arg index {i} out of bounds"))
            })?;
        // SAFETY: the ABI keeps arg `i` within the frame, holding a value of type
        // `ty` that stays live for the call.
        let base = unsafe { self.frame_ptr.add(slot.offset as usize) };
        // SAFETY: forwarded from the ABI guarantee above; serialization
        // performs no VM-heap allocation.
        unsafe { crate::value_conv::bcs::serialize(self.guard, base, ty) }
    }

    fn required_descriptor(&self, i: usize) -> Option<DescriptorId> {
        self.abi.required_descriptor(i)
    }

    fn return_type(&self, i: usize) -> VMResult<InternedType> {
        self.abi.return_type(i).ok_or_else(|| {
            native_invariant_violation(format!(
                "Return index {} out of bounds (num_returns={})",
                i,
                self.abi.returns().len(),
            ))
        })
    }

    fn enum_descriptor(&self, ty: InternedType) -> Option<DescriptorId> {
        self.guard.enum_descriptor(ty)
    }

    fn resolve_function<'a>(
        &'a self,
        address: AccountAddress,
        module_name: &IdentStr,
        func_name: &IdentStr,
        expected_ty: InternedType,
    ) -> VMResult<Result<Boxed<'a, Opaque>, FunctionResolutionError>> {
        // TODO(security): the caller-supplied address and module name are
        // interned before the load, even if no such module exists, and nothing
        // charges for it.
        let module_id = self.guard.module_id_of(&address, module_name);

        let func_ref = match self
            .loader
            .resolve_function(module_id, func_name, expected_ty)?
        {
            Ok(func_ref) => func_ref,
            Err(err) => return Ok(Err(err)),
        };

        // SAFETY: heap and rws are distinct fields (see the aliasing rule).
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        let obj = alloc_obj(
            heap,
            self.guard,
            rws,
            &self.pool,
            self.extensions,
            self.frame_ptr,
            TopFrame::Native(self.abi),
            CLOSURE_DESCRIPTOR_ID,
        )?;
        // A resolved function is public, so the closure is persistent. It
        // captures nothing, so the mask is empty and the captured-data pointer
        // stays at the null `alloc_obj` zeroed it to.
        //
        // SAFETY: `obj` is a freshly allocated closure object.
        unsafe {
            write_closure_func_ref_and_mask(
                obj,
                &ClosureFuncRef::Unresolved(func_ref),
                true,
                ClosureMask::empty(),
            );
        }
        // SAFETY: `obj` is a live heap object.
        Ok(Ok(Boxed::from_handle(unsafe {
            self.pool.root_object(obj)
        })))
    }

    fn constant_serialized_size(&self, ty: InternedType) -> VMResult<Option<u64>> {
        let size = crate::value_conv::bcs::fixed_serialized_size(self.guard, ty)?;
        Ok(size.map(|n| n as u64))
    }

    unsafe fn compare(&self, a: *const u8, b: *const u8, ty: InternedType) -> VMResult<Ordering> {
        // SAFETY: forwarded from this method's contract.
        unsafe { crate::value_cmp::compare(self.guard, a, b, ty) }
    }

    unsafe fn format_value(
        &self,
        base: *const u8,
        ty: InternedType,
        options: &FormatOptions,
    ) -> VMResult<String> {
        let mut out = String::new();
        // SAFETY: forwarded from this method's contract.
        unsafe { crate::value_display::display(self.guard, base, ty, options, &mut out)? };
        Ok(out)
    }

    fn field_offset(&self, ty: InternedType, i: usize) -> VMResult<Option<u32>> {
        let layout = self.guard.layout_by_ty(ty).ok_or({
            RuntimeError::InvariantViolation(RuntimeInvariantViolation::ValueLayoutNotFound)
        })?;
        let LayoutKind::Struct { fields } = &layout.kind else {
            return Ok(None);
        };
        Ok(fields.get(i).map(|field| field.offset))
    }

    unsafe fn new_enum<'a, V: VMValue<'a>>(
        &'a self,
        descriptor: DescriptorId,
        tag: u64,
        value: V,
    ) -> VMResult<Boxed<'a, Opaque>> {
        let payload = ENUM_DATA_OFFSET + V::FRAME_SLOT_SIZE;
        // The heap is borrowed only inside this call, so it is not held while
        // the caller-supplied `write_to_frame` runs below.
        let obj = self.alloc_object(OBJECT_HEADER_SIZE + payload, descriptor)?;
        // SAFETY: `obj` has `payload` bytes. No GC runs before these writes:
        // `write_to_frame` must not allocate (`VMValue`'s `# Safety` contract).
        unsafe {
            write_enum_tag(obj, tag);
            value.write_to_frame(obj, ENUM_DATA_OFFSET);
        }
        // SAFETY: `obj` is a freshly allocated, live heap object.
        Ok(Boxed::from_handle(unsafe { self.pool.root_object(obj) }))
    }

    fn table_contains(
        &self,
        handle: TableHandle,
        key: &[u8],
        value_ty: InternedType,
    ) -> VMResult<bool> {
        // SAFETY: `rws` is reborrowed exclusively here.
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        let storage_key = InMemoryStorageKey::table_item(handle, key.into(), value_ty);
        // Table items never belong to a resource group.
        Ok(rws.exists(self.resource_provider, &storage_key, None)?)
    }

    fn table_borrow(
        &self,
        handle: TableHandle,
        key: &[u8],
        mutable: bool,
        value_ty: InternedType,
    ) -> VMResult<Option<Ref<'_, Opaque>>> {
        // Table items never belong to a resource group.
        self.borrow_entry(
            &InMemoryStorageKey::table_item(handle, key.into(), value_ty),
            None,
            mutable,
        )
    }

    // TODO(cleanup): See if there's a way to separate out argument-reading from boxing.
    //       Currently they are both handled here for GC-safety.
    fn box_arg<'a>(
        &'a self,
        value_arg: usize,
        descriptor: DescriptorId,
    ) -> VMResult<Boxed<'a, Opaque>> {
        if self.returns_started.get() {
            return Err(native_invariant_violation(format!(
                "box_arg({value_arg}) called after a return value was written"
            )));
        }
        let slot = self.abi.args().get(value_arg).copied().ok_or_else(|| {
            native_invariant_violation(format!("box_arg: arg index {value_arg} out of bounds"))
        })?;
        let size = slot.size as usize;
        // SAFETY: heap and rws are distinct fields (see the aliasing rule).
        borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });

        // Allocate first, then copy the value out of the frame, so to be
        // GC-safe.
        let obj = alloc_or_gc(
            heap,
            self.guard,
            rws,
            &self.pool,
            self.extensions,
            self.frame_ptr,
            TopFrame::Native(self.abi),
            |h| heap_alloc(h, OBJECT_HEADER_SIZE + size, descriptor),
        )?;
        // SAFETY: the arg slot lies within the frame and `obj` has `size` payload
        // bytes; no GC runs between the allocation and this copy.
        unsafe {
            std::ptr::copy_nonoverlapping(self.frame_ptr.add(slot.offset as usize), obj, size);
        }
        // Root the boxed object so it survives later allocations and is
        // GC-relocated.
        // SAFETY: `obj` is a freshly allocated, live heap object.
        Ok(Boxed::from_handle(unsafe { self.pool.root_object(obj) }))
    }

    fn table_add(
        &self,
        handle: TableHandle,
        key: &[u8],
        value: Boxed<'_, Opaque>,
        value_ty: InternedType,
    ) -> VMResult<bool> {
        let storage_key = InMemoryStorageKey::table_item(handle, key.into(), value_ty);
        let obj = NonNull::new(value.ptr())
            .ok_or_else(|| native_invariant_violation("table_add: null boxed value".into()))?;
        // SAFETY: `rws` is reborrowed exclusively here.
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        // Table items never belong to a resource group.
        match rws.move_to(self.resource_provider, &storage_key, None, obj) {
            Ok(()) => Ok(true),
            Err(RuntimeError::ResourceAlreadyExists { .. }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn table_remove(
        &self,
        handle: TableHandle,
        key: &[u8],
        value_ty: InternedType,
    ) -> VMResult<Option<Boxed<'_, Opaque>>> {
        let storage_key = InMemoryStorageKey::table_item(handle, key.into(), value_ty);
        // SAFETY: `rws` is reborrowed exclusively here; no other borrow is live.
        borrow_cell!(let rws = unsafe { &mut **self.rws.get() });
        // Table items never belong to a resource group.
        let ptr = match rws.try_move_from(self.resource_provider, &storage_key, None) {
            Ok(EntryPtr::Writable(ptr)) => ptr,
            Ok(EntryPtr::NonWritable(ptr)) => {
                // Copy-on-write: an external or older-epoch value must be copied
                // into the local heap before it is taken out.
                borrow_cell!(let heap = unsafe { &mut **self.heap.get() });
                // SAFETY: `ptr` is a live object (provider- or older-epoch-owned).
                let copied = unsafe {
                    deep_copy_or_gc(
                        heap,
                        self.guard,
                        rws,
                        &self.pool,
                        self.extensions,
                        self.frame_ptr,
                        TopFrame::Native(self.abi),
                        ptr,
                    )
                }?;
                rws.commit_move_from(&storage_key);
                copied
            },
            Err(RuntimeError::ResourceDoesNotExist { .. }) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        // Root the removed object so it survives later GC
        // SAFETY: `ptr` is the live entry value just taken out of storage.
        Ok(Some(Boxed::from_handle(unsafe {
            self.pool.root_object(ptr.as_ptr())
        })))
    }

    fn get_extension<T: NativeExtension>(&self) -> VMResult<RefMut<'_, T>> {
        self.extensions.get_mut::<T>()
    }

    fn debugging_enabled(&self) -> bool {
        self.debug_stack.is_some()
    }

    fn debug_stack_trace(&self) -> VMResult<String> {
        let Some(stack) = self.debug_stack else {
            return Err(native_invariant_violation(
                "stack trace requested outside debug mode".to_string(),
            ));
        };
        // Walk from the frame calling this native, which V1 excludes too: it
        // is not on V1's call stack while a native runs.
        //
        // SAFETY: the caller's frame is live and its metadata chain follows
        // the call protocol. The loader owns every function on the chain, so
        // they outlive this call.
        let callers = unsafe { walk_callers(stack, self.caller_fp())? };
        let mut out = "Call Stack:\n".to_string();
        // Function names follow V1's rendering.
        // TODO(completeness): render type arguments, locals, the source
        // location, a code window and the operand stack as V1 does.
        for (i, (func, offset)) in callers.iter().rev().enumerate() {
            let name = match frame_module(func.module_id()) {
                Some(module_id) => format!("0x{module_id}::{}", func.name()),
                None => "script::main".to_string(),
            };
            out.push_str(&format!("    [{i}] {name} @ {offset}\n"));
        }
        Ok(out)
    }
}

/// A family of [`ProductionNativeContext`] types indexed by a lifetime.
pub struct ProductionContextFamily;

impl NativeContextFamily for ProductionContextFamily {
    type Of<'a> = ProductionNativeContext<'a>;
}

/// Shorthand for the [`NativeFunction`] used by the production VM.
pub type ProductionNativeFunction = NativeFunction<ProductionContextFamily>;

/// The registry of native functions available. Stores a function table paired
/// with a resolver that can map a native function (by its name) to its
/// index in the table or actual implementation.
//
// TODO(cleanup): rename to `NativeRegistry`. There is a single registry, and
// "production" is an overloaded, misused term.
pub struct ProductionNativeRegistry {
    funcs: Vec<ProductionNativeFunction>,
    names: Vec<NativeName>,
    by_name: UnorderedMap<NativeName, NativeIdx>,
    /// `(address, module, function)` of every registered native, across all
    /// dispatches.
    // TODO(cleanup): only serves the loader's native-shadowing check. Remove it
    // with `is_registered` once lowering chooses `CallNative` from the callee
    // definition's `is_native` flag.
    qualified_names: UnorderedSet<(AccountAddress, &'static str, &'static str)>,
}

impl ProductionNativeRegistry {
    /// Builds a registry from native entries, placing each entry's function
    /// pointer and name at the same [`NativeIdx`].
    ///
    /// # Panics
    ///
    /// Panics if two entries are register under the same key.
    pub fn with_natives(entries: Vec<(NativeName, ProductionNativeFunction)>) -> Self {
        let mut funcs = Vec::with_capacity(entries.len());
        let mut names = Vec::with_capacity(entries.len());
        let mut by_name = UnorderedMap::with_capacity(entries.len());
        let mut qualified_names = UnorderedSet::with_capacity(entries.len());
        for (position, (name, func)) in entries.into_iter().enumerate() {
            let idx = NativeIdx(position as u32);
            if by_name.insert(name, idx).is_some() {
                panic!(
                    "native `{}::{}` registered more than once",
                    name.module, name.function
                );
            }
            qualified_names.insert((name.address, name.module, name.function));
            funcs.push(func);
            names.push(name);
        }
        Self {
            funcs,
            names,
            by_name,
            qualified_names,
        }
    }

    /// A registry with no natives.
    pub fn new() -> Self {
        Self {
            funcs: vec![],
            names: vec![],
            by_name: UnorderedMap::new(),
            qualified_names: UnorderedSet::new(),
        }
    }

    /// Number of registered natives.
    pub fn len(&self) -> usize {
        self.funcs.len()
    }

    /// Returns true if there are no registered native functions.
    pub fn is_empty(&self) -> bool {
        self.funcs.is_empty()
    }

    /// Returns the function pointer for a native, if one exists.
    pub fn lookup_by_idx(&self, idx: NativeIdx) -> Option<ProductionNativeFunction> {
        self.funcs.get(idx.0 as usize).copied()
    }

    /// Returns the name of the native registered at the specified index.
    pub fn name_by_idx(&self, idx: NativeIdx) -> Option<&NativeName> {
        self.names.get(idx.0 as usize)
    }
}

impl Default for ProductionNativeRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeResolver for ProductionNativeRegistry {
    /// Resolves the native function's name to its registered index. If the
    /// native is not registered, returns [`None`].
    ///
    /// When resolving generic natives, first checks if there is a native that
    /// has already been instantiated (monomorphic). If such a native does not
    /// exist, fallbacks to returning an index of the polymorphic implementation.
    fn resolve(
        &self,
        module: InternedModuleId,
        function: InternedIdentifier,
        ty_args: InternedTypeList,
    ) -> Option<NativeIdx> {
        let module_id = view_module_id(module);
        let address = *module_id.address();
        let module = view_name(module_id.name());
        let function = view_name(function);

        let query = NativeName {
            address,
            module,
            function,
            dispatch: Dispatch::Monomorphic(view_type_list(ty_args)),
        };
        if let Some(idx) = self.by_name.get(&query) {
            return Some(*idx);
        }
        self.by_name
            .get(&NativeName {
                dispatch: Dispatch::Polymorphic,
                ..query
            })
            .copied()
    }

    fn is_registered(&self, module: InternedModuleId, function: InternedIdentifier) -> bool {
        let module_id = view_module_id(module);
        self.qualified_names.contains(&(
            *module_id.address(),
            view_name(module_id.name()),
            view_name(function),
        ))
    }
}
