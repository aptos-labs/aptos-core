// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Interpreter with unified stack (frame metadata inlined in linear memory)
//! and a bump-allocated heap with copying GC.

use crate::{
    error::{
        ArithOp, ReportedIntValue, RuntimeError, RuntimeInvariantViolation, RuntimeStatus,
        Signedness, VecOp,
    },
    global_storage::{EntryPtr, GroupEntry, ResourceReadWriteSet, StorageFeeMode, WriteClass},
    heap::{
        alloc_or_gc, check_heap_guards, deep_copy_batch_or_gc, deep_copy_or_gc, deserialize_or_gc,
        evacuate_session_roots,
        macros::{alloc_captured_data, alloc_obj, alloc_vec, gc_collect, grow_vec_ref},
        poison_dead_elements, FrozenHeap, Heap, TopFrame,
    },
    invariant_violation,
    memory::{
        copy_8, read_account_address, read_bool, read_closure_mask, read_closure_persistent,
        read_descriptor, read_enum_tag, read_fat_ptr, read_int, read_obj_size, read_ptr, read_u32,
        read_u64, read_u8, read_vec_len, vec_elem_ptr, write_bool, write_closure_func_ref_and_mask,
        write_enum_tag, write_fat_ptr, write_int, write_ptr, write_u32, write_u64, write_u8,
        MemoryRegion,
    },
    native_context::{LoaderAccess, ProductionNativeContext, ProductionNativeRegistry},
    poison,
    reentrancy::ReentrancyState,
    types::{
        ABORT_MESSAGE_SIZE_LIMIT, DEFAULT_HEAP_SIZE, DEFAULT_STACK_SIZE, META_SAVED_FP_OFFSET,
        META_SAVED_FUNC_PTR_OFFSET, META_SAVED_PC_OFFSET, VEC_DATA_OFFSET, VEC_LENGTH_OFFSET,
        VEC_PUSHBACK_INIT_CAPACITY,
    },
    value_cmp, value_conv,
    value_conv::{
        bcs::{materialize_raw_captures, DeserializeHooks},
        rust::write_value,
    },
};
use mono_move_core::{
    borrow_cell,
    interner::{
        identifier_of, is_script_module_id, module_id_of, view_function_ref, InternedFunctionRef,
        InternedIdentifier, InternedModuleId,
    },
    native::{
        FunctionResolutionError, NativeABI, NativeExtension, NativeExtensions, NativeIdx,
        NativeName, NativeStatus, RootPool,
    },
    next_captured_value_offset,
    storage::resource_provider::InMemoryStorageKey,
    strip_ref,
    types::{
        is_assignable, is_signer_or_signer_immut_ref, view_type, view_type_list, InternedType,
        InternedTypeList, Type,
    },
    BytecodeOffset, CallClosureOp, CallFrame, CmpKind, CodeOffset, ConstantPoolIndex,
    ErrorLocation, FrameOffset, Function, FunctionDefinitionIndex, FunctionRef, GasMeter,
    IntBinaryOp, IntCastOp, IntNegateOp, IntOperand, IntShiftOp, IntTy, LayoutId, LayoutKind,
    LayoutProvider, MicroOp, OwnedPointers, PackClosureOp, PerturbConfig, PerturbCounter,
    PointerMap, PointerMapBuilder, PreparedModule, ResourceProvider, ShiftOperand,
    SlotMetadataContext, VMInternalError, VMResult, VecPackOp, VecUnpackOp,
    CAPTURED_DATA_BLOB_SIZE_OFFSET, CAPTURED_DATA_LAYOUT_ID_OFFSET, CAPTURED_DATA_TAG_MATERIALIZED,
    CAPTURED_DATA_TAG_MATERIALIZED_RAW, CAPTURED_DATA_TAG_OFFSET, CAPTURED_DATA_TAG_RAW,
    CAPTURED_DATA_VALUES_OFFSET, CAPTURED_DATA_VALUES_SIZE_OFFSET,
    CLOSURE_CAPTURED_DATA_PTR_OFFSET, CLOSURE_DESCRIPTOR_ID, CLOSURE_FUNC_REF_OFFSET,
    FRAME_METADATA_SIZE, FUNC_REF_PAYLOAD_OFFSET, FUNC_REF_TAG_OFFSET, FUNC_REF_TAG_RESOLVED,
    FUNC_REF_TAG_UNRESOLVED, MAX_ALIGN, OBJECT_HEADER_SIZE,
};
use mono_move_global_context::LoadedModule;
use mono_move_loader::{Loader, ModuleReadSet};
use move_core_types::{
    account_address::AccountAddress,
    function::ClosureMask,
    identifier::{IdentStr, Identifier},
    int256::{I256, U256},
    language_storage::ModuleId,
    vm_status::AbortLocation,
};
use move_value_view::MoveValueView;
use rand::{rngs::StdRng, Rng, SeedableRng};
use std::{
    cell::{Ref, UnsafeCell},
    fmt,
    ptr::{null, NonNull},
};

/// Resolves the resource-group container a resource type belongs to from the
/// read-set-pinned defining module, or [`None`] for an own storage slot.
macro_rules! resolve_resource_group {
    ($loader:expr, $read_set:expr, $ty:expr) => {{
        let Type::Nominal {
            module_id, name, ..
        } = view_type($ty)
        else {
            // Global-storage ops always operate on nominal (struct/enum) types.
            invariant_violation!(Unreachable(
                "resource type must be a nominal type".to_string()
            ));
        };
        let arena_ref = $loader.guard().arena_ref_for_module_id(*module_id);
        Ok::<Option<InternedType>, VMInternalError>(
            $read_set.get_loaded(arena_ref)?.resource_group_of(name),
        )
    }};
}

/// Gives a native call loader access while hiding the loader's lifetimes behind
/// a trait object. See [`LoaderAccess`].
struct LoaderAdapter<'a, 'guard> {
    loader: &'a Loader<'guard, 'guard>,
    /// Held in an [`UnsafeCell`] because [`LoaderAccess`] takes `&self` but the
    /// loader needs the read-set by `&mut`. As in [`ProductionNativeContext`],
    /// at most one borrow is live at a time, which the `unsafe_cell_reborrow`
    /// lint checks.
    read_set: UnsafeCell<&'a mut ModuleReadSet<'guard>>,
    /// The transaction's gas meter, charged by loads. Held like `read_set`.
    gas_meter: UnsafeCell<&'a mut GasMeter<'guard>>,
}

impl LoaderAccess for LoaderAdapter<'_, '_> {
    fn resource_group_of(&self, ty: InternedType) -> VMResult<Option<InternedType>> {
        // SAFETY: this is the only borrow of the read-set while the call runs.
        borrow_cell!(let read_set = unsafe { &**self.read_set.get() });
        resolve_resource_group!(self.loader, read_set, ty)
    }

    fn resolve_function(
        &self,
        module_id: InternedModuleId,
        func_name: &IdentStr,
        expected_ty: InternedType,
    ) -> VMResult<Result<InternedFunctionRef, FunctionResolutionError>> {
        // SAFETY: these are the only borrows of the read-set and the gas meter
        // while the call runs.
        borrow_cell!(let read_set = unsafe { &mut **self.read_set.get() });
        borrow_cell!(let gas_meter = unsafe { &mut **self.gas_meter.get() });
        self.loader
            .resolve_function(read_set, gas_meter, module_id, func_name, expected_ty)
    }
}

// ---------------------------------------------------------------------------
// Runtime state
// ---------------------------------------------------------------------------

/// The VM's virtual registers.
///
/// # Performance note
///
/// The dispatch loop operates on a local copy that the compiler can hopefully
/// keep in real CPU registers, writing it back only on entry/exit. A reference
/// to these must never escape into a non-inlined function, or the compiler may
/// be forced to spill them to the stack.
#[derive(Clone, Copy)]
pub(crate) struct VMRegisters {
    /// Index of the next instruction to execute within `func`'s code.
    pub(crate) pc: usize,
    /// Frame pointer of the current call frame.
    pub(crate) fp: *mut u8,
    /// The function currently executing.
    // TODO(cleanup): dereference through the execution guard so the lifetime
    // proof is explicit, instead of raw `as_ref` calls across the interpreter.
    pub(crate) func: NonNull<Function>,
}

impl VMRegisters {
    /// Sentinel `pc` marking a context with no function installed yet.
    /// Guarded at every entry point that would touch the registers, so the
    /// dangling function pointer is never dereferenced.
    const IDLE_PC: usize = usize::MAX;

    /// Registers initialized with a fresh root frame, ready to begin execution.
    fn new(stack: &MemoryRegion, func: &Function) -> Self {
        Self {
            pc: 0,
            fp: root_frame_base(stack),
            func: NonNull::from(func),
        }
    }

    /// Registers of an idle context; [`Self::new`] via `prepare_call` must run
    /// before execution.
    //
    // TODO(cleanup): `func` has no value until the first call, so this hands
    // out a dangling pointer and leans on `is_idle` instead of the `NonNull`
    // invariant. Look for ways to get rid of this workaround in the future.
    fn idle(stack: &MemoryRegion) -> Self {
        Self {
            pc: Self::IDLE_PC,
            fp: root_frame_base(stack),
            func: NonNull::dangling(),
        }
    }

    fn is_idle(&self) -> bool {
        self.pc == Self::IDLE_PC
    }
}

/// Frame pointer of the root call frame, which sits above the stack's sentinel
/// frame metadata.
fn root_frame_base(stack: &MemoryRegion) -> *mut u8 {
    assert!(
        stack.len() > FRAME_METADATA_SIZE,
        "stack is too small to hold a root frame"
    );
    // SAFETY: the offset is within `stack`, checked above.
    unsafe { stack.as_ptr().add(FRAME_METADATA_SIZE) }
}

/// The function pointer saved in the metadata below the frame at `fp`: that
/// frame's caller, or null for the root frame.
///
/// # Safety
///
/// `fp` must point at a live frame, whose metadata sits immediately below it.
#[inline(always)]
unsafe fn saved_caller_ptr(fp: *mut u8) -> *const Function {
    // SAFETY: the caller guarantees `fp` is a live frame pointer, so the
    // metadata below it is readable.
    unsafe { read_ptr(fp.sub(FRAME_METADATA_SIZE), META_SAVED_FUNC_PTR_OFFSET) as *const Function }
}

/// Frame metadata flag: the reentrancy checker recorded the call that pushed
/// this frame, and this frame's `Return` pops that record. Packed into the top
/// bit of the `saved_pc` word.
/// Return PCs stay below `2^63`: they cannot exceed the instruction count,
/// which is bounded by Rust's `isize::MAX` allocation limit. The root frame has
/// no reentrancy record, so its flag is never set.
const CHECKED_FRAME_FLAG: u64 = 1 << 63;

/// Whether the reentrancy checker recorded the call that pushes a frame, so
/// the callee's `Return` pops that record. Exempt and native calls are
/// `Unchecked`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameFlag {
    Checked,
    Unchecked,
}

/// Returns the return address saved in the frame at `fp`, and its flag.
///
/// # Safety
///
/// `fp` must point at a live frame, whose metadata sits immediately below it.
#[inline(always)]
pub(crate) unsafe fn saved_return_pc(fp: *mut u8) -> (usize, FrameFlag) {
    // SAFETY: the caller guarantees `fp` is a live frame pointer, so the
    // metadata below it is readable.
    let saved_pc = unsafe { read_u64(fp.sub(FRAME_METADATA_SIZE), META_SAVED_PC_OFFSET) };
    let flag = if saved_pc & CHECKED_FRAME_FLAG == 0 {
        FrameFlag::Unchecked
    } else {
        FrameFlag::Checked
    };
    ((saved_pc & !CHECKED_FRAME_FLAG) as usize, flag)
}

/// How a session ends.
pub enum FinishMode {
    /// The session ran the storage fee pass, which computed the metadata of
    /// the slots it wrote. Writes after the pass may not create a slot.
    AfterFeePass,
    /// The session ran no storage fee pass, as a system transaction does.
    /// Nothing is charged. A slot the session created has zero deposits and is
    /// stamped with `creation_time_usecs`, and an existing slot keeps its
    /// metadata.
    NoFeePass { creation_time_usecs: u64 },
}

/// What a finished transaction leaves behind: the frozen heap, the
/// global-storage read-write set, and the native extensions (event store and
/// friends).
///
/// Read-write-set writes and extension entries point into the owned frozen heap,
/// so the parts are only valid together; the heap outlives them because it is
/// the last field. Reads of values from other arenas carry their own pins
/// (see [`StorageRead::ExternalHeap`](mono_move_core::StorageRead)). Read-write-set
/// keys and some extension entries, notably emitted events, hold interned types
/// backed by the global arena, so the block's `GlobalContext` must outlive these
/// effects; nothing here borrows it, so that is a caller invariant.
//
// TODO(security): prove at compile time that the block's `GlobalContext` guard
// is held.
//
// TODO(correctness): a closure in these effects may be in the `Resolved` state,
// holding a pointer to a leaked `Function`. That keeps the function's memory
// pinned for as long as the effects are readable, and binds the value to the
// module version it was resolved against. A later transaction reading it after
// that module is upgraded must re-resolve the closure, as V1 does with the
// module hash it records on resolution. V1's `closure_stale_generic_ability`
// and `init_module_closure_store` e2e tests cover this, and fail under
// MonoMove. Must land before package publishing.
pub struct SessionEffects {
    read_write_set: ResourceReadWriteSet,
    extensions: NativeExtensions,
    /// Owns the allocations referenced by the read-write set and extensions.
    /// Those hold raw pointers into it, so the heap only needs to outlive them.
    /// Declared last because fields drop in declaration order.
    heap: std::sync::Arc<FrozenHeap>,
}

impl SessionEffects {
    /// The transaction's global-storage read-write set.
    pub fn read_write_set(&self) -> &ResourceReadWriteSet {
        &self.read_write_set
    }

    /// Yields each write, with its [`WriteClass`] and the resource-group
    /// container it belongs to (or [`None`] for an own slot). Callers must sort
    /// before emitting.
    pub fn writes_unordered(
        &self,
    ) -> impl Iterator<Item = (&InMemoryStorageKey, WriteClass, Option<InternedType>)> {
        self.read_write_set.writes_unordered()
    }

    /// Yields each resource group the transaction wrote, by the group's own
    /// key. Callers must not depend on the order.
    pub fn written_groups_unordered(
        &self,
    ) -> impl Iterator<Item = (&InMemoryStorageKey, &GroupEntry)> {
        self.read_write_set.written_groups_unordered()
    }

    /// The resource group at `group_key`, if the transaction wrote it.
    pub fn written_group(&self, group_key: &InMemoryStorageKey) -> Option<&GroupEntry> {
        self.read_write_set.written_group(group_key)
    }

    /// Returns the frozen heap allocation backing the written values.
    pub fn frozen_heap(&self) -> std::sync::Arc<FrozenHeap> {
        self.heap.clone()
    }

    /// Immutable access to one of the transaction's native extensions.
    pub fn extension<T: NativeExtension>(&self) -> VMResult<Ref<'_, T>> {
        self.extensions.get::<T>()
    }
}

/// Places one call's arguments in parameter order, checking each value against
/// its declared type. `signer` writes the address into a by-value `signer`
/// slot, or points a `&signer` slot at the caller's address, which must then
/// outlive the call. Other reference parameters are refused.
pub struct CallBuilder<'a, 'guard> {
    interp: &'a mut InterpreterContext<'guard>,
    func: &'a Function,
    /// Index of the parameter the next placement fills.
    next_param: usize,
}

/// A call that returned or aborted. Holds the interpreter until dropped, so
/// the return values or the abort's stack trace stay readable and no other
/// call can be built over them.
pub struct CompletedCall<'a, 'guard> {
    interp: &'a InterpreterContext<'guard>,
    func: &'a Function,
    status: RuntimeStatus,
}

/// A call that failed with a VM error. Holds the interpreter until dropped,
/// so the error's stack trace stays readable.
pub struct CallError<'a, 'guard> {
    interp: &'a InterpreterContext<'guard>,
    error: VMInternalError,
}

impl<'a, 'guard> CallBuilder<'a, 'guard> {
    /// The parameter types of the called function.
    pub fn param_tys(&self) -> &[InternedType] {
        &self.func.param_tys
    }

    /// Advances to the next parameter, returning its slot's address and type.
    ///
    /// There is no need to check the size of the slot as we've already checked
    /// that the entire entry frame fits onto the stack in [`InterpreterContext::build_call`].
    fn next_slot(&mut self) -> VMResult<(*mut u8, InternedType)> {
        let index = self.next_param;
        let (Some(slot), Some(ty)) = (
            self.func.param_slots.get(index),
            self.func.param_tys.get(index),
        ) else {
            invariant_violation!(Unreachable(
                "more arguments than the function's parameters".to_string()
            ));
        };
        self.next_param += 1;
        // SAFETY: the offset is a parameter slot of the root frame, which
        // `build_call` checked fits on the stack.
        let dst = unsafe {
            self.interp
                .stack
                .as_ptr()
                .add(FRAME_METADATA_SIZE + usize::from(slot.offset))
        };
        Ok((dst, *ty))
    }

    /// Advances to the next parameter, failing if it is a reference.
    fn next_value_slot(&mut self) -> VMResult<(*mut u8, InternedType)> {
        let (dst, ty) = self.next_slot()?;
        if strip_ref(ty).is_some() {
            return Err(RuntimeError::Unsupported("reference parameters").into());
        }
        Ok((dst, ty))
    }

    /// Fills the next parameter with `signer`, by value or by reference as
    /// the parameter declares. The address must outlive the call and sit
    /// outside the VM heap, out of the GC's reach.
    pub fn signer(&mut self, addr: &'a AccountAddress) -> VMResult<()> {
        let (dst, ty) = self.next_slot()?;
        if !is_signer_or_signer_immut_ref(ty) {
            invariant_violation!(Unreachable("the parameter is not a signer".to_string()));
        }
        let addr_bytes: &'a [u8] = addr.as_ref();
        if matches!(view_type(ty), Type::Signer) {
            // SAFETY: the slot is 32 bytes wide per its type.
            unsafe {
                std::ptr::copy_nonoverlapping(addr_bytes.as_ptr(), dst, AccountAddress::LENGTH)
            };
        } else {
            // `&signer`, per the predicate.
            // SAFETY: the slot is a reference slot per its type, and the
            // address outlives the call.
            unsafe { write_fat_ptr(dst, 0usize, addr_bytes.as_ptr(), 0) };
        }
        Ok(())
    }

    /// Places a Rust value as the next parameter. Its shape must match the
    /// parameter's Move type.
    ///
    /// On error, the parameter slot is left partially written and the call
    /// must be abandoned.
    pub fn arg<T: MoveValueView + ?Sized>(&mut self, value: &T) -> VMResult<()> {
        let (dst, ty) = self.next_value_slot()?;
        let guard = self.interp.loader.guard();
        // SAFETY: `dst` and `ty` come from the function's own signature, so
        // the slot is writable for the type's in-memory size.
        unsafe {
            write_value(guard, &mut self.interp.heap, ty, value, dst).map_err(VMInternalError::new)
        }
    }

    /// Places a BCS-encoded argument.
    ///
    /// On error, the parameter slot is left partially written and the call
    /// must be abandoned.
    pub fn arg_bcs(&mut self, bytes: &[u8]) -> VMResult<()> {
        let (dst, ty) = self.next_value_slot()?;
        let guard = self.interp.loader.guard();
        // SAFETY: `dst` and `ty` come from the function's own signature, so
        // the slot is writable for the type's in-memory size.
        unsafe { value_conv::bcs::deserialize_into(guard, &mut self.interp.heap, ty, bytes, dst) }
    }

    /// Places a BCS-encoded argument from an untrusted source, refusing the
    /// framework values that fail validation (e.g. String that is not valid utf-8).
    ///
    /// On error, the parameter slot may be left partially written and the call
    /// must be abandoned.
    pub fn arg_bcs_untrusted(&mut self, bytes: &[u8]) -> VMResult<()> {
        // Taken before the hooks below borrow the interpreter's fields.
        let (dst, ty) = self.next_slot()?;

        // The `0x1::object::ObjectCore` type, needed for checking that a valid
        // object sits under a deserialized address, is interned once per
        // context.
        let guard = self.interp.loader.guard();
        let object_core = guard.framework_symbols().object_core;

        // Set up the hooks required for validating certain value types, deserialized from
        // untrusted bytes.
        let mut hooks = Hooks {
            loader: &self.interp.loader,
            read_set: &mut self.interp.read_set,
            resource_provider: self.interp.resource_provider,
            read_write_set: &mut self.interp.read_write_set,
            object_core,
        };

        struct Hooks<'a, 'guard> {
            loader: &'a Loader<'guard, 'guard>,
            read_set: &'a mut ModuleReadSet<'guard>,
            resource_provider: &'guard dyn ResourceProvider,
            read_write_set: &'a mut ResourceReadWriteSet,
            object_core: InternedType,
        }

        impl DeserializeHooks for Hooks<'_, '_> {
            /// Relies on lowering to have published `ty`'s layout and
            /// descriptor and recorded its module in the read set.
            fn resource_exists(
                &mut self,
                address: AccountAddress,
                ty: InternedType,
            ) -> VMResult<bool> {
                let group = resolve_resource_group!(self.loader, self.read_set, ty)?;
                Ok(self.read_write_set.exists(
                    self.resource_provider,
                    &InMemoryStorageKey::resource(address, ty),
                    group,
                )?)
            }

            fn object_core_type(&self) -> InternedType {
                self.object_core
            }
        }

        // Deserialize in untrusted mode, performing validation for certain
        // framework types.
        //
        // SAFETY: `dst` and `ty` come from the function's own signature, so
        // the slot is writable for the type's in-memory size.
        unsafe {
            value_conv::bcs::deserialize_untrusted(
                guard,
                &mut self.interp.heap,
                ty,
                bytes,
                dst,
                &mut hooks,
            )
        }
        .map_err(|e| VMInternalError::new(e.into_runtime_error()))
    }

    /// Runs the call. Returns a [`CompletedCall`] if it returns or aborts, or
    /// a [`CallError`] on a VM error.
    pub fn run(mut self) -> Result<CompletedCall<'a, 'guard>, CallError<'a, 'guard>> {
        let result = self.run_to_status();
        let CallBuilder { interp, func, .. } = self;
        match result {
            Ok(status) => Ok(CompletedCall {
                interp,
                func,
                status,
            }),
            Err(error) => Err(CallError { interp, error }),
        }
    }

    fn run_to_status(&mut self) -> VMResult<RuntimeStatus> {
        if self.next_param != self.func.param_slots.len() {
            invariant_violation!(Unreachable(
                "not enough arguments for the function".to_string()
            ));
        }
        self.interp.prepare_call(self.func)?;
        if self.interp.perturb.heap_guard() {
            return self.interp.run_checking_heap_guards();
        }
        self.interp.run()
    }
}

impl<'guard> CompletedCall<'_, 'guard> {
    /// How the call ended.
    pub fn status(&self) -> &RuntimeStatus {
        &self.status
    }

    /// Consumes the call and returns its status.
    pub fn into_status(self) -> RuntimeStatus {
        self.status
    }

    /// The interpreter the call ran on.
    pub fn interpreter(&self) -> &InterpreterContext<'guard> {
        self.interp
    }

    /// Returns the stack trace of an aborted call: the callers of the aborting
    /// frame, most recent first. Empty for a successful call or an abort in
    /// the root frame.
    pub fn stack_trace(&self) -> VMResult<Vec<CallFrame>> {
        self.interp.stack_trace()
    }

    /// BCS-serializes the return values in declaration order, pairing each value
    /// with its type. Call only after the call succeeded: otherwise the return
    /// slots hold no values and this is an invariant violation. Fails if any
    /// return type is a reference.
    pub fn bcs_serialize_return_values(&self) -> VMResult<Vec<(InternedType, Vec<u8>)>> {
        let RuntimeStatus::Success = self.status else {
            invariant_violation!(Unreachable(
                "return values of a call that did not succeed".to_string()
            ));
        };
        let return_tys = view_type_list(self.func.return_tys);
        if return_tys.iter().any(|&ty| strip_ref(ty).is_some()) {
            return Err(RuntimeError::Unsupported("reference return values").into());
        }
        let guard = self.interp.loader.guard();
        // SAFETY: after a successful run, the root frame's return slots hold
        // values of their declared types, none of them a reference (checked
        // above); the interpreter's heap still owns every reachable object,
        // and the guard outlives the interpreter.
        unsafe {
            let base = root_frame_base(&self.interp.stack);
            self.func
                .return_slots
                .iter()
                .zip(return_tys)
                .map(|(slot, &ty)| {
                    value_conv::bcs::serialize(guard, base.add(usize::from(slot.offset)), ty)
                        .map(|bytes| (ty, bytes))
                })
                .collect()
        }
    }
}

impl CallError<'_, '_> {
    /// Returns the stack trace of the failed call: the callers of the failing
    /// frame, most recent first. Empty for an error in the root frame.
    pub fn stack_trace(&self) -> VMResult<Vec<CallFrame>> {
        self.interp.stack_trace()
    }

    /// Consumes the call and returns its error.
    pub fn into_error(self) -> VMInternalError {
        self.error
    }
}

impl From<CallError<'_, '_>> for VMInternalError {
    fn from(err: CallError<'_, '_>) -> Self {
        err.error
    }
}

impl fmt::Debug for CallError<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.error, f)
    }
}

impl fmt::Display for CallError<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.error, f)
    }
}

/// The [`ModuleId`] naming a frame's module, or [`None`] for a script frame.
pub(crate) fn frame_module(module_id: InternedModuleId) -> Option<ModuleId> {
    (!is_script_module_id(module_id)).then(|| module_id_of(module_id))
}

/// Materializes the [`AbortLocation`] naming the module that raised an abort.
fn abort_location(module_id: InternedModuleId) -> AbortLocation {
    frame_module(module_id).map_or(AbortLocation::Script, AbortLocation::Module)
}

/// The bytecode instruction the micro-op at `pc` originates from, or `None`
/// when `pc` is past the end of the code.
fn bytecode_origin(
    func: &Function,
    pc: usize,
) -> Option<(FunctionDefinitionIndex, BytecodeOffset)> {
    func.code
        .origins()
        .get(pc)
        .map(|&offset| (func.def_idx, offset))
}

/// Materializes the [`AbortLocation`] naming a native's own module from its
/// name. The name's parts are process-static literals, so the module name is
/// always a valid identifier in practice.
fn native_abort_location(name: &NativeName) -> VMResult<AbortLocation> {
    match Identifier::new(name.module) {
        Ok(module) => Ok(AbortLocation::Module(ModuleId::new(name.address, module))),
        Err(_) => invariant_violation!(Unreachable(
            "native module name is not a valid identifier".to_string()
        )),
    }
}

#[cold]
#[inline(never)]
fn stored_closure_target_not_persistent(callee: &Function) -> VMInternalError {
    VMInternalError::new(RuntimeError::InvariantViolation(
        RuntimeInvariantViolation::StoredClosureTargetNotPersistent {
            module: Box::new(module_id_of(callee.module_id())),
            function: identifier_of(view_function_ref(callee.func_ref).func_name),
        },
    ))
}

/// Checks a lazily resolved closure target against the closure's function type
/// at the call site, as V1's runtime type checks do. Each provided argument must
/// be assignable to the callee's parameter, and each callee result to the
/// expected result.
fn check_closure_signature(
    callee: &Function,
    mask: ClosureMask,
    closure_ty: InternedType,
) -> VMResult<()> {
    let Type::Function { args, results, .. } = view_type(closure_ty) else {
        invariant_violation!(ClosureTypeNotFunction);
    };
    let args = view_type_list(*args);
    let results = view_type_list(*results);
    let returns = view_type_list(callee.return_tys);
    let params = callee
        .param_tys
        .iter()
        .enumerate()
        .filter(|&(param_idx, _)| !mask.is_captured(param_idx))
        .map(|(_, &ty)| ty);
    let params_match = params.clone().count() == args.len()
        && params
            .zip(args)
            .all(|(param, &arg)| is_assignable(param, arg));
    let results_match = returns.len() == results.len()
        && returns
            .iter()
            .zip(results)
            .all(|(&ret, &result)| is_assignable(result, ret));
    if !(params_match && results_match) {
        return Err(VMInternalError::new(RuntimeError::InvariantViolation(
            RuntimeInvariantViolation::ClosureSignatureMismatch {
                module: Box::new(module_id_of(callee.module_id())),
                function: identifier_of(view_function_ref(callee.func_ref).func_name),
            },
        )));
    }
    Ok(())
}

/// Attaches the faulting micro-op's originating instruction, or only the
/// executing function's module when the program counter is past the end of the
/// code.
#[cold]
fn locate_bytecode_failure(err: VMInternalError, regs: VMRegisters) -> VMInternalError {
    // SAFETY: `regs.func` points at the function that was executing, which the
    // execution guard keeps alive.
    let func = unsafe { regs.func.as_ref() };
    let offset = func.code.origins().get(regs.pc).copied();
    let location = match (frame_module(func.module_id()), offset) {
        (None, Some(offset)) => ErrorLocation::ScriptInstruction { offset },
        (None, None) => ErrorLocation::Script,
        (Some(module), Some(offset)) => ErrorLocation::Instruction {
            module,
            function: func.def_idx,
            offset,
        },
        (Some(module), None) => ErrorLocation::Module(module),
    };
    err.at(location)
}

/// Attributes a rejected reentrant call to the module of the calling frame's
/// caller, without a function or bytecode offset. Rejection requires
/// cross-module reentry, so the calling frame has a caller.
///
/// # Safety
///
/// `fp` must point at a live frame, whose saved function pointer is null or
/// names a live function.
#[cold]
unsafe fn locate_rejected_call(err: VMInternalError, fp: *mut u8) -> VMInternalError {
    // SAFETY: guaranteed by the caller.
    match unsafe { saved_caller_ptr(fp).as_ref() } {
        Some(caller) => err
            .at(frame_module(caller.module_id())
                .map_or(ErrorLocation::Script, ErrorLocation::Module)),
        None => err,
    }
}

/// Returns the callers of the frame identified by `regs`, most recent caller
/// first, each at its call instruction. See [`walk_callers`].
///
/// # Safety
///
/// Same as [`walk_callers`], with `regs.fp` as the frame pointer.
#[cold]
unsafe fn walk_stack_trace(stack: &MemoryRegion, regs: VMRegisters) -> VMResult<Vec<CallFrame>> {
    // SAFETY: forwarded from the caller.
    let callers = unsafe { walk_callers(stack, regs.fp)? };
    Ok(callers
        .into_iter()
        .map(|(caller, offset)| CallFrame {
            module: frame_module(caller.module_id()),
            function: caller.def_idx,
            offset,
        })
        .collect())
}

/// Returns the callers of the frame at `fp`, most recent caller first, each
/// with the bytecode offset of its call instruction. Excludes the frame at
/// `fp` itself, so the root frame has no callers.
///
/// Each callee frame starts at a higher address than its caller. Bounds and
/// ordering checks require each caller's frame pointer to be lower than its
/// callee's and within the stack, preventing an unbounded walk through a
/// corrupted chain.
///
/// # Safety
///
/// `fp` must point to the root frame of `stack`, to a live frame of the
/// current run, or to a frame from its last run with the stack unchanged since.
/// The metadata chain must be the one written by the call protocol, and every
/// function it references must stay alive while `stack` is borrowed.
// TODO(completeness): consider including the current frame. It is excluded to
// match V1, and because the error or abort location already records it.
#[cold]
pub(crate) unsafe fn walk_callers(
    stack: &MemoryRegion,
    mut fp: *mut u8,
) -> VMResult<Vec<(&Function, BytecodeOffset)>> {
    let lowest = root_frame_base(stack);
    let highest = stack.as_ptr().wrapping_add(stack.len());
    let mut frames = Vec::new();
    loop {
        if !(lowest..highest).contains(&fp) {
            invariant_violation!(Unreachable(
                "stack trace: a frame pointer is outside the stack".to_string()
            ));
        }
        // SAFETY: `fp` is at or above the root frame, so the metadata below
        // it is inside the stack; per the contract, a non-null saved function
        // pointer there names a live function.
        let caller = unsafe { saved_caller_ptr(fp).as_ref() };
        let Some(caller) = caller else {
            return Ok(frames);
        };
        let meta = unsafe { fp.sub(FRAME_METADATA_SIZE) };
        // The saved pc is the return address, one past the call micro-op.
        let (return_pc, _) = unsafe { saved_return_pc(fp) };
        let Some((_, offset)) = return_pc
            .checked_sub(1)
            .and_then(|call_pc| bytecode_origin(caller, call_pc))
        else {
            invariant_violation!(Unreachable(format!(
                "stack trace: no bytecode origin for the call returning to micro-op {return_pc} of `{}`",
                caller.name()
            )));
        };
        frames.push((caller, offset));
        let caller_fp = unsafe { read_ptr(meta, META_SAVED_FP_OFFSET) };
        if caller_fp >= fp {
            invariant_violation!(Unreachable(
                "stack trace: a caller's frame pointer is not below its callee's".to_string()
            ));
        }
        fp = caller_fp;
    }
}

/// Per-transaction interpreter context with a unified call stack and a
/// GC-managed heap: owns the transaction state (code loader and read-set, gas
/// meter, native extensions, resource read-write set) and the machine state
/// (stack, heap, VM registers). Each `build_call` is one session; the heap and
/// read-write set live across the sessions of a transaction.
pub struct InterpreterContext<'guard> {
    /// Per-transaction code loader; also the access point for the execution
    /// guard (descriptor/layout lookups). The loader's global-context
    /// lifetime is shrunk to `'guard` (covariance): nothing the interpreter
    /// exposes outlives the guard.
    pub(crate) loader: Loader<'guard, 'guard>,
    /// Read-set of the modules loaded by this transaction.
    read_set: ModuleReadSet<'guard>,
    pub(crate) gas_meter: GasMeter<'guard>,
    /// A process-wide global native function table.
    natives: &'guard ProductionNativeRegistry,
    /// Per-transaction native extensions, shared across native calls.
    pub(crate) extensions: NativeExtensions,
    resource_provider: &'guard dyn ResourceProvider,

    /// The VM registers; the dispatch loop works on a local copy and writes it
    /// back here on exit.
    pub(crate) registers: VMRegisters,
    stack: MemoryRegion,
    pub(crate) heap: Heap,
    /// Auxiliary GC root set for temporarily-live heap pointers that are
    /// not yet stored in any frame slot (e.g. between two allocations in a
    /// fused micro-op, or in native functions).
    pub(crate) root_pool: RootPool,
    /// Per-transaction global-storage state: working map of cached
    /// reads / pending writes, linear journal for rollback, and
    /// checkpoint stack.
    pub(crate) read_write_set: ResourceReadWriteSet,
    /// Per-session reentrancy checker state.
    reentrancy: ReentrancyState,
    rng: StdRng,
    /// See [`InterpreterOptions::enable_debugging`].
    enable_debugging: bool,
    /// The perturbations this context runs under, from the execution guard.
    perturb: PerturbConfig,
    /// Stream counter for frame poison fills.
    poison_fills: PerturbCounter,
}

/// Construction options for an [`InterpreterContext`].
//
// TODO(cleanup): move into a VM-wide config outside the runtime crate once one
// exists.
pub struct InterpreterOptions {
    /// The VM heap's capacity in bytes.
    pub heap_size: usize,
    /// Debug mode. It only affects the debug natives: `0x1::debug::native_print`
    /// prints to stdout, and `0x1::debug::native_stack_trace` returns the
    /// caller's call stack. Outside debug mode, the first does nothing and the
    /// second returns an empty string. Nothing else changes.
    ///
    /// Enable it only for local testing, such as unit tests and test harnesses,
    /// where V1 enables its `testing` feature. Never enable it on validators or
    /// wherever execution must be deterministic: the stack trace is a value
    /// visible to Move code, so nodes in different modes can diverge.
    pub enable_debugging: bool,
}

impl Default for InterpreterOptions {
    fn default() -> Self {
        Self {
            heap_size: DEFAULT_HEAP_SIZE,
            enable_debugging: false,
        }
    }
}

impl<'guard> InterpreterContext<'guard> {
    /// Creates a context with no call prepared, with default options.
    pub fn new(
        loader: Loader<'guard, 'guard>,
        gas_meter: GasMeter<'guard>,
        resource_provider: &'guard dyn ResourceProvider,
        natives: &'guard ProductionNativeRegistry,
    ) -> Self {
        Self::new_with_options(
            loader,
            gas_meter,
            resource_provider,
            natives,
            InterpreterOptions::default(),
        )
    }

    /// Creates a context with no call prepared.
    pub fn new_with_options(
        loader: Loader<'guard, 'guard>,
        gas_meter: GasMeter<'guard>,
        resource_provider: &'guard dyn ResourceProvider,
        natives: &'guard ProductionNativeRegistry,
        options: InterpreterOptions,
    ) -> Self {
        // INVARIANT: a call zeroes the non-parameter slots of every frame that
        // holds heap pointers, so a reused region never exposes a stale byte as
        // a pointer. Frames without pointer slots are not zeroed and keep the
        // previous transaction's bytes; the specializer is what guarantees
        // those slots are written before they are read.
        //
        // INVARIANT: the root frame's metadata sits below every frame, so no
        // call writes it. It is written explicitly below.
        let stack = loader.guard().take_region(DEFAULT_STACK_SIZE);
        let perturb = loader.guard().perturb();
        let mut heap = if perturb.heap_guard() {
            Heap::with_guard_room(loader.guard(), options.heap_size)
        } else {
            Heap::from_region(loader.guard().take_region(options.heap_size))
        };
        heap.set_perturb(perturb);

        // Built before the metadata writes below: it asserts the region is
        // large enough to hold them.
        let registers = VMRegisters::idle(&stack);
        let base = stack.as_ptr();

        // Root frame metadata. The GC walks the stack through saved metadata
        // and stops at a null `saved_func_ptr`. A reused region holds the
        // previous transaction's pointer here, which would send the walk past
        // the root frame.
        //
        // SAFETY: `base` starts a region of at least `FRAME_METADATA_SIZE`
        // bytes.
        unsafe {
            write_u64(base, META_SAVED_PC_OFFSET, 0);
            write_ptr(base, META_SAVED_FP_OFFSET, null());
            write_ptr(base, META_SAVED_FUNC_PTR_OFFSET, null());
        }

        Self {
            loader,
            read_set: ModuleReadSet::new(),
            gas_meter,
            natives,
            extensions: NativeExtensions::new(),
            resource_provider,
            registers,
            stack,
            heap,
            root_pool: RootPool::new(),
            read_write_set: ResourceReadWriteSet::new(),
            reentrancy: ReentrancyState::new(),
            rng: StdRng::seed_from_u64(0),
            enable_debugging: options.enable_debugging,
            perturb,
            poison_fills: PerturbCounter::ZERO,
        }
    }

    /// Install the per-transaction native extensions. Replaces any previously
    /// installed set.
    pub fn with_extensions(mut self, extensions: NativeExtensions) -> Self {
        self.extensions = extensions;
        self
    }

    /// Resolve a runtime function call: look the target up in the read-set,
    /// falling back to the [`Loader`] on cache miss. May trigger lazy module
    /// loading, gas charge on a cache miss, and lowering of the function's
    /// code.
    pub fn load_function(
        &mut self,
        module_id: InternedModuleId,
        name: InternedIdentifier,
        ty_args: InternedTypeList,
    ) -> VMResult<&'guard Function> {
        let ptr = self.loader.load_function(
            &mut self.read_set,
            &mut self.gas_meter,
            module_id,
            name,
            ty_args,
        )?;
        // SAFETY: the function lives in an arena the guard keeps alive.
        Ok(unsafe { ptr.as_ref_unchecked() })
    }

    /// Like [`Self::load_function`], for the target of a closure. Also checks
    /// the target's type-argument constraints.
    fn load_closure_target(
        &mut self,
        module_id: InternedModuleId,
        name: InternedIdentifier,
        ty_args: InternedTypeList,
    ) -> VMResult<&'guard Function> {
        let ptr = self.loader.load_closure_target(
            &mut self.read_set,
            &mut self.gas_meter,
            module_id,
            name,
            ty_args,
        )?;
        // SAFETY: the function lives in an arena the guard keeps alive.
        Ok(unsafe { ptr.as_ref_unchecked() })
    }

    /// Loads a script from its bytes and returns its `main` instantiated with
    /// `ty_args`.
    pub fn load_script(
        &mut self,
        code: &[u8],
        ty_args: InternedTypeList,
    ) -> VMResult<&'guard Function> {
        let ptr =
            self.loader
                .load_script(&mut self.read_set, &mut self.gas_meter, code, ty_args)?;
        // SAFETY: the function lives in an arena the guard keeps alive.
        Ok(unsafe { ptr.as_ref_unchecked() })
    }

    /// The module `module_id`, loaded and charged if this transaction has not
    /// loaded it yet.
    pub fn load_module(&mut self, module_id: InternedModuleId) -> VMResult<&'guard LoadedModule> {
        let arena_ref = self.loader.guard().arena_ref_for_module_id(module_id);
        match self.read_set.get(arena_ref) {
            None => self
                .loader
                .load_module(&mut self.read_set, &mut self.gas_meter, arena_ref),
            Some(_) => self.read_set.get_loaded(arena_ref),
        }
    }

    /// The resource of type `ty` stored at `address`, or `None` if there is
    /// none. The read is recorded like one made by Move code, and the modules
    /// defining `ty` are loaded and charged.
    pub fn read_resource(
        &mut self,
        address: AccountAddress,
        ty: InternedType,
    ) -> VMResult<Option<NonNull<u8>>> {
        self.loader
            .publish_resource_type(&mut self.read_set, &mut self.gas_meter, ty)?;
        let group = self.resource_group_of(ty)?;
        Ok(self.read_write_set.read(
            self.resource_provider,
            &InMemoryStorageKey::resource(address, ty),
            group,
        )?)
    }

    /// A module some loaded function came from. Loading the function loaded
    /// its module into the read set, so a miss is an invariant violation.
    fn prepared_module(&self, module_id: InternedModuleId) -> VMResult<&'guard PreparedModule> {
        let arena_ref = self.loader.guard().arena_ref_for_module_id(module_id);
        Ok(&self.read_set.get_loaded(arena_ref)?.ir().module)
    }

    /// Resolve a constant from `module_id`'s constant pool, returning its
    /// interned type and BCS bytes.
    fn load_constant(
        &self,
        module_id: InternedModuleId,
        idx: ConstantPoolIndex,
    ) -> VMResult<(InternedType, &'guard [u8])> {
        let module = self.prepared_module(module_id)?;
        Ok((
            module.interned_constant_type_at(idx),
            module.constant_data_at(idx),
        ))
    }

    /// Resolves the resource-group container a resource type belongs to, or
    /// [`None`] if it lives in its own storage slot. Membership is read from the
    /// resource's defining module, which must be available.
    fn resource_group_of(&self, ty: InternedType) -> VMResult<Option<InternedType>> {
        resolve_resource_group!(self.loader, self.read_set, ty)
    }

    /// Returns the transaction's read-set.
    pub fn read_set(&self) -> &ModuleReadSet<'guard> {
        &self.read_set
    }

    pub fn set_rng_seed(&mut self, seed: u64) {
        self.rng = StdRng::seed_from_u64(seed);
    }

    pub fn gc_count(&self) -> usize {
        self.heap.gc_count
    }

    /// The VM heap. Exposed so callers can read heap-resident values.
    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    pub fn extensions(&self) -> &NativeExtensions {
        &self.extensions
    }

    /// Takes a checkpoint (opening a new sub-session): checkpoints the
    /// read-write set and signals every native extension. The two advance in
    /// lockstep, so a single [`Self::rollback`] depth undoes a checkpoint's
    /// effects across both.
    pub fn checkpoint(&mut self) -> VMResult<()> {
        self.read_write_set.checkpoint();
        self.extensions.checkpoint()
    }

    /// Rolls back the `n` most recent checkpoints across the read-write set and
    /// every native extension. `n == 0` is a no-op; `n` beyond the current
    /// depth is an invariant violation. The read-write set rolls back first, so
    /// an underflow is caught before any extension is touched.
    pub fn rollback(&mut self, n: usize) -> VMResult<()> {
        self.read_write_set.rollback(n)?;
        self.extensions.rollback(n)
    }

    pub fn checkpoint_depth(&self) -> usize {
        self.read_write_set.checkpoint_depth()
    }

    pub fn current_epoch(&self) -> u64 {
        self.read_write_set.current_epoch()
    }

    pub fn journal_len(&self) -> usize {
        self.read_write_set.journal_len()
    }

    /// Remaining gas balance.
    pub fn gas_balance(&self) -> u64 {
        self.gas_meter.balance()
    }

    /// The storage fee pass: computes the size of every value the session has
    /// written so far, and the metadata of every slot written, with deposits
    /// at `prices`. Slots the session created are stamped with
    /// `creation_time_usecs`.
    ///
    /// Runs again after more writes, recomputing everything. A rollback
    /// restores what the pass computed before the checkpoint.
    ///
    /// Fails on a written value that cannot be serialized, or if reading the
    /// slot of a resource group the session wrote fails, which a speculative
    /// read can cause.
    pub fn process_storage_fees(
        &mut self,
        prices: &SlotMetadataContext,
        creation_time_usecs: u64,
    ) -> VMResult<()> {
        // SAFETY: every read-write-set entry holds initialized values of the
        // type at its key.
        unsafe {
            self.read_write_set.record_fee_pass(
                self.loader.guard(),
                self.resource_provider,
                StorageFeeMode::Priced(prices),
                creation_time_usecs,
            )
        }
    }

    /// Consumes the context, returning the transaction's side effects for
    /// publication. The effects are copied out of the session heap into a
    /// buffer sized to what the session allocated, which is then frozen into
    /// them, so every heap pointer they hold stays valid for as long as they
    /// live. Their interned types are not: the effects do not borrow the guard,
    /// so the caller must keep the global arena alive until the effects are
    /// dropped.
    ///
    /// Fails on a VM bug, on a written value that cannot be serialized, if a
    /// slot was created after the fee pass, or if reading the slot of a
    /// resource group the transaction wrote fails, which a speculative read
    /// can cause. A VM bug during the copy leaves the session heap
    /// half-forwarded, so nothing is recoverable afterwards and the block has
    /// to be aborted.
    pub fn finish(self, mode: FinishMode) -> VMResult<SessionEffects> {
        let Self {
            loader,
            read_set: _,
            gas_meter: _,
            natives: _,
            extensions,
            resource_provider,
            registers: _,
            stack,
            heap,
            root_pool,
            mut read_write_set,
            reentrancy: _,
            rng: _,
            enable_debugging: _,
            perturb,
            poison_fills: _,
        } = self;

        // The call stack is gone and every handle is scoped to one allocation,
        // so the read-write set and the extensions are the complete root set.
        // A root left behind means evacuation would miss it and overwrite the
        // original with a forwarding marker.
        if root_pool.has_live_roots() {
            invariant_violation!(LiveRootAtSessionEnd);
        }

        if perturb.heap_guard() {
            // Check guards before resource comparison and evacuation. An out-of-bounds
            // write could corrupt a value used by the comparison or a header used by GC.
            check_heap_guards(&heap)?;
        }

        let guard = loader.guard();
        // Before the evacuation, so a demoted copy is no longer a root.
        //
        // SAFETY: every read-write-set entry holds initialized values of the
        // type at its key, and no rollback can follow the session's end.
        unsafe { read_write_set.drop_unchanged_writes(guard) }?;
        // TODO(perf): the undo journal and checkpoints are dead from here on,
        // but the read-write set keeps them for as long as the effects live,
        // which Block-STM extends to the end of the block. Clear them here.

        // TODO(perf): the evacuated region is never returned to the pool. It
        // outlives the session inside an `Arc<FrozenHeap>`, so returning it
        // needs a hook on the last drop.
        let to_space = guard.take_region(heap.used().max(MAX_ALIGN));
        let evacuated =
            evacuate_session_roots(&heap, to_space, guard, &mut read_write_set, &extensions)?;
        guard.return_region(heap.into_region());
        guard.return_region(stack);

        // After the regions are back in the pool, so a speculative failure here
        // does not lose them.
        //
        // SAFETY: every read-write-set entry holds initialized values of the
        // type at its key, now in the evacuated heap, and nothing mutates a
        // written value from here on.
        unsafe {
            match mode {
                FinishMode::AfterFeePass => {
                    read_write_set.finalize_writes(guard, resource_provider)
                },
                FinishMode::NoFeePass {
                    creation_time_usecs,
                } => read_write_set.compute_state_value_infos(
                    guard,
                    resource_provider,
                    StorageFeeMode::Free,
                    creation_time_usecs,
                ),
            }
        }?;

        Ok(SessionEffects {
            read_write_set,
            extensions,
            #[allow(clippy::arc_with_non_send_sync)]
            heap: std::sync::Arc::new(FrozenHeap::new(evacuated)),
        })
    }

    /// Consumes the context of a session whose writes are dropped. The
    /// returned effects hold the session's reads, and no writes or extensions.
    pub fn discard(self) -> SessionEffects {
        let Self {
            loader,
            read_set: _,
            gas_meter: _,
            natives: _,
            extensions,
            resource_provider: _,
            registers: _,
            stack,
            heap,
            root_pool: _,
            mut read_write_set,
            reentrancy: _,
            rng: _,
            enable_debugging: _,
            perturb: _,
            poison_fills: _,
        } = self;

        // Writes and extensions are the only pointers into the session heap
        // that outlive the session.
        read_write_set.clear_writes();
        drop(extensions);

        let guard = loader.guard();
        guard.return_region(heap.into_region());
        guard.return_region(stack);

        let empty_heap = Heap::from_region(guard.take_region(MAX_ALIGN));
        SessionEffects {
            read_write_set,
            extensions: NativeExtensions::new(),
            #[allow(clippy::arc_with_non_send_sync)]
            heap: std::sync::Arc::new(FrozenHeap::new(empty_heap)),
        }
    }

    /// Runs `f` with gas metering suspended: the meter is swapped for an
    /// effectively unbounded one and restored afterwards, so loads and
    /// execution inside `f` never touch the transaction's budget. Used for
    /// system code (prologue, epilogue) that runs unmetered by design. The
    /// swapped-in meter keeps the interrupt listener, so a session that polls
    /// for interrupts keeps polling inside `f`.
    pub fn unmetered<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let unbounded = self.gas_meter.unbounded();
        let saved = std::mem::replace(&mut self.gas_meter, unbounded);
        let result = f(self);
        self.gas_meter = saved;
        result
    }

    /// Set up the context for executing the given function, initializing the
    /// vm registers and the stack, while leaving the heap untouched.
    fn prepare_call(&mut self, func: &Function) -> VMResult<()> {
        let base = self.stack.as_ptr();

        self.registers = VMRegisters::new(&self.stack, func);
        self.reentrancy.reset(func);

        // Sentinel metadata -- this is needed so we don't have to special-case
        // the root frame.
        unsafe {
            write_u64(base, META_SAVED_PC_OFFSET, 0);
            write_ptr(base, META_SAVED_FP_OFFSET, null());
            write_ptr(base, META_SAVED_FUNC_PTR_OFFSET, null());
        }

        // Initialize everything beyond the parameters (locals, metadata,
        // callee arg/return region) so pointer slots start as null: under
        // `poison` fill it with poison and null the pointer slots, otherwise
        // zero it if `func.zero_frame` asks for it.
        if let Some(seed) = self.perturb.poison_seed() {
            // SAFETY: `VMRegisters::new` set `fp` to the root frame base, the
            // frame pointer of `func`, and `build_call` checked that the root
            // frame's extended frame fits on the stack from there. There is no
            // caller. The call takes `&mut self`, so no reference derived from
            // `self`, including one into the stack, is live across it.
            unsafe { self.poison_new_frame(self.registers.fp, func, None, seed) }?;
        } else if func.zero_frame {
            unsafe {
                std::ptr::write_bytes(
                    self.registers.fp.add(func.param_region_size),
                    0,
                    func.extended_frame_size - func.param_region_size,
                );
            }
        }
        Ok(())
    }

    /// Poisons `func`'s locals, metadata, and callee argument and return area.
    /// Within that range, GC scans the slots in `func.frame_layout` and the
    /// immediate caller's frame map at every collection. Clearing those slots,
    /// including pointers inside nested structs, makes unwritten roots read
    /// as null. Slots traced only at a safe point retain the poison so GC can
    /// detect a scan before the first write.
    ///
    /// The collector also scans older frames. The specializer builds their
    /// frame layouts from home slots only, which lie below their callee
    /// regions.
    ///
    /// # Safety
    ///
    /// `fp` must be a frame pointer for `func` whose extended frame lies in
    /// the stack, the frame of `caller`, if any, must end at `fp`, and no
    /// reference may borrow the bytes of `func`'s extended frame past its
    /// parameters.
    #[cold]
    #[inline(never)]
    unsafe fn poison_new_frame(
        &mut self,
        fp: *mut u8,
        func: &Function,
        caller: Option<&Function>,
        seed: u64,
    ) -> VMResult<()> {
        let stream = self.poison_fills.advance();
        let start = func.param_region_size;
        let end = func.extended_frame_size;
        // SAFETY: the range is `func`'s extended frame past its parameters,
        // which lies in the stack and which no reference borrows (this
        // function's contract).
        unsafe {
            poison::fill_range(fp, start, end, seed, stream);
            self.null_pointer_slots(fp, start, end, &func.frame_layout.pointers)?;
        }
        if let Some(caller) = caller {
            let caller_frame_size = caller.frame_size();
            // SAFETY: the caller's frame ends at `fp` (this function's
            // contract), so its frame pointer is `caller_frame_size` below,
            // and the range is the one just poisoned, as offsets from that
            // frame pointer: in the stack, and borrowed by no reference.
            unsafe {
                self.null_pointer_slots(
                    fp.sub(caller_frame_size),
                    caller_frame_size.saturating_add(start),
                    caller_frame_size.saturating_add(end),
                    &caller.frame_layout.pointers,
                )?;
            }
        }
        Ok(())
    }

    /// Poisons `[start, end)` relative to the caller's `fp`, clearing its
    /// `frame_layout` pointer slots in that range. The range covers the callee
    /// area beyond the returned values, or a native's return area beyond its
    /// arguments.
    ///
    /// # Safety
    ///
    /// `fp` must be the frame pointer of `caller`, `[fp + start, fp + end)`
    /// must lie in the stack, and no reference may borrow it.
    #[cold]
    #[inline(never)]
    unsafe fn poison_callee_range(
        &mut self,
        caller: &Function,
        fp: *mut u8,
        start: usize,
        end: usize,
        seed: u64,
    ) -> VMResult<()> {
        let stream = self.poison_fills.advance();
        // SAFETY: forwarded from this function's contract: `[fp + start,
        // fp + end)` lies in the stack and no reference borrows it.
        unsafe {
            poison::fill_range(fp, start, end, seed, stream);
            self.null_pointer_slots(fp, start, end, &caller.frame_layout.pointers)
        }
    }

    /// Clears each traced pointer word wholly within the frame-relative byte
    /// range `[start, end)`. Traversal fails if a nested entry does not
    /// resolve to a struct layout.
    ///
    /// # Safety
    ///
    /// `[fp + start, fp + end)` must be writable stack memory that no reference
    /// borrows.
    unsafe fn null_pointer_slots(
        &self,
        fp: *mut u8,
        start: usize,
        end: usize,
        pointers: &PointerMap,
    ) -> VMResult<()> {
        if start >= end || pointers.end() as usize <= start {
            return Ok(());
        }
        pointers
            .for_each_slot(
                self.loader.guard(),
                0,
                &mut Vec::new(),
                |slot| -> Result<(), RuntimeError> {
                    // SAFETY: the caller provides exclusive write access to
                    // the range. `null_slot` checks that the whole word fits.
                    unsafe { poison::null_slot(fp, start, end, slot) };
                    Ok(())
                },
            )
            .map_err(VMInternalError::new)
    }

    /// Wipes the transaction state but reuses the allocated buffers, so a
    /// repeat-run harness keeps construction out of its measured loop.
    /// Extensions are left installed.
    ///
    /// TODO(cleanup): figure out if there's a way to remove this without
    /// affecting the benchmarks.
    pub fn reset_for_test(&mut self, gas_budget: u64) {
        self.heap.reset();
        self.read_write_set = ResourceReadWriteSet::new();
        self.root_pool = RootPool::new();
        self.gas_meter.reset(gas_budget);
        self.rng = StdRng::seed_from_u64(0);
    }

    // INVARIANT: the readers below require a root call that ran to completion,
    // and read the slot as the type that call returned. Before such a call the
    // root slots hold the previous transaction's bytes on a reused stack, and a
    // pointer slot points into a heap that is already gone.

    /// Read a u64 from the root frame's slot 0 (where the result lands).
    pub fn root_result_u64_for_test(&self) -> u64 {
        // SAFETY: the caller guarantees a completed call that wrote an 8-byte
        // result to slot 0, so every byte read is initialized.
        unsafe { read_u64(self.stack.as_ptr(), FRAME_METADATA_SIZE) }
    }

    /// Read `size` raw bytes from the root frame at the given byte offset. For
    /// tests inspecting an entry/native function's raw return slots.
    pub fn root_result_bytes_for_test(&self, offset: u32, size: u32) -> &[u8] {
        // SAFETY: the caller guarantees a completed call that wrote all `size`
        // bytes at `offset`, so the slice lies in the stack and is initialized.
        unsafe {
            let base = self
                .stack
                .as_ptr()
                .add(FRAME_METADATA_SIZE + offset as usize);
            std::slice::from_raw_parts(base, size as usize)
        }
    }

    /// Starts a call to `func`. Fails if the function's frame does not fit on
    /// the stack. `func` must live as long as the execution guard because
    /// callee frames keep its address for later stack traces.
    pub fn build_call<'a>(
        &'a mut self,
        func: &'guard Function,
    ) -> VMResult<CallBuilder<'a, 'guard>> {
        if !self
            .stack
            .contains_range(root_frame_base(&self.stack), func.extended_frame_size)
        {
            return Err(VMInternalError::new(RuntimeError::StackOverflow));
        }
        // Reset the trace before argument placement can overwrite frame
        // metadata from the previous run.
        self.registers = VMRegisters::idle(&self.stack);
        Ok(CallBuilder {
            interp: self,
            func,
            next_param: 0,
        })
    }
}

// ---------------------------------------------------------------------------
// Arithmetic helpers
// ---------------------------------------------------------------------------
//
// All arithmetic micro-ops follow one of a few shapes — read 1 or 2 u64
// frame slots, apply a (possibly fallible) computation, write the result
// to a destination slot. The helpers below capture each shape so the
// `step()` arms stay one line each and the read/write boilerplate lives
// in one place.
//
// `#[inline(always)]` ensures the closures and the helper itself are
// folded into the caller in release builds.
//
// TODO(perf): re-verify inlining after non-trivial changes to the helpers,
// the call sites, or the rustc/LLVM versions the workspace pins to.

/// `dst <- op(lhs_slot, rhs_slot)` (infallible).
#[inline(always)]
unsafe fn binop_u64<F: FnOnce(u64, u64) -> u64>(
    fp: *mut u8,
    dst: FrameOffset,
    lhs: FrameOffset,
    rhs: FrameOffset,
    op: F,
) {
    // SAFETY: `fp` is the current frame pointer and `lhs`/`rhs`/`dst` are
    // in-bounds 8-byte slots within that frame (enforced by the verifier).
    unsafe {
        let a = read_u64(fp, lhs);
        let b = read_u64(fp, rhs);
        write_u64(fp, dst, op(a, b));
    }
}

/// `dst <- op(lhs_slot, rhs_slot)` (fallible).
#[inline(always)]
unsafe fn checked_binop_u64<F: FnOnce(u64, u64) -> Option<u64>>(
    fp: *mut u8,
    dst: FrameOffset,
    lhs: FrameOffset,
    rhs: FrameOffset,
    op: F,
) -> Option<()> {
    // SAFETY: `fp` is the current frame pointer and `lhs`/`rhs`/`dst` are
    // in-bounds 8-byte slots within that frame (enforced by the verifier).
    unsafe {
        let a = read_u64(fp, lhs);
        let b = read_u64(fp, rhs);
        let v = op(a, b)?;
        write_u64(fp, dst, v);
        Some(())
    }
}

/// `dst <- op(src_slot, imm)` (infallible).
#[inline(always)]
unsafe fn imm_op_u64<F: FnOnce(u64, u64) -> u64>(
    fp: *mut u8,
    dst: FrameOffset,
    src: FrameOffset,
    imm: u64,
    op: F,
) {
    // SAFETY: `fp` is the current frame pointer and `src`/`dst` are
    // in-bounds 8-byte slots within that frame (enforced by the verifier).
    unsafe {
        let a = read_u64(fp, src);
        write_u64(fp, dst, op(a, imm));
    }
}

/// `dst <- op(src_slot, imm)` (fallible).
#[inline(always)]
unsafe fn checked_imm_op_u64<F: FnOnce(u64, u64) -> Option<u64>>(
    fp: *mut u8,
    dst: FrameOffset,
    src: FrameOffset,
    imm: u64,
    op: F,
) -> Option<()> {
    // SAFETY: `fp` is the current frame pointer and `src`/`dst` are
    // in-bounds 8-byte slots within that frame (enforced by the verifier).
    unsafe {
        let a = read_u64(fp, src);
        let v = op(a, imm)?;
        write_u64(fp, dst, v);
        Some(())
    }
}

/// `dst <- op(lhs_slot, rhs_slot_as_shift)`. The shift amount lives in
/// a 1-byte slot (Move bytecode invariant); only that byte is read.
/// Return `Err(shift)` if the shift amount is `>= 64`.
#[inline(always)]
unsafe fn shift_u64<F: FnOnce(u64, u64) -> u64>(
    fp: *mut u8,
    dst: FrameOffset,
    lhs: FrameOffset,
    rhs: FrameOffset,
    op: F,
) -> Result<(), u8> {
    // SAFETY: `fp` is the current frame pointer; `lhs`/`dst` are in-bounds
    // 8-byte slots and `rhs` is an in-bounds 1-byte slot within that frame
    // (enforced by the verifier).
    unsafe {
        let shift = read_u8(fp, rhs);
        if shift >= 64 {
            return Err(shift);
        }
        let v = read_u64(fp, lhs);
        write_u64(fp, dst, op(v, shift as u64));
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Unspecialized integer op dispatchers
// ---------------------------------------------------------------------------

/// [`U256`]'s `Shl`/`Shr` trait impls require `Self` as the rhs.
#[inline(always)]
fn u256_from_u8(x: u8) -> U256 {
    let mut bytes = [0u8; 32];
    bytes[0] = x;
    U256::from_le_bytes(bytes)
}

/// Resolve the enum fat pointer at `enum_ref` and its runtime tag to the
/// field's location `(heap_object_ptr, object_relative_offset)` via the
/// per-tag `offsets` table. A tag past the table is heap corruption (a
/// well-formed enum's tag is always in range) and surfaces as an invariant
/// violation; a `None` hole means the runtime variant does not declare the
/// field, a user-level `EnumVariantMismatch` error.
///
/// # Safety
///
/// `fp + enum_ref` must hold a valid fat pointer to a live enum heap object.
#[inline(always)]
unsafe fn variant_field_loc(
    fp: *mut u8,
    enum_ref: FrameOffset,
    offsets: &[Option<u32>],
) -> VMResult<(*mut u8, u32)> {
    // SAFETY: forwarded from this function's contract.
    let (ref_base, ref_off) = unsafe { read_fat_ptr(fp, enum_ref) };
    let obj_ptr = unsafe { read_ptr(ref_base, ref_off as usize) };
    let tag = unsafe { read_enum_tag(obj_ptr) };
    let Some(variant_offset) = offsets.get(tag as usize) else {
        // A tag past the variant table is heap corruption (a well-formed
        // enum's tag is always in range), not a user-level mismatch.
        invariant_violation!(EnumTagOutOfRange {
            tag,
            variant_count: offsets.len(),
        });
    };
    match variant_offset {
        Some(offset) => Ok((obj_ptr, *offset)),
        // Tag in range but this variant does not declare the field (move
        // semantics for this is a runtime error).
        None => Err(VMInternalError::new(RuntimeError::EnumVariantMismatch {
            tag,
        })),
    }
}

// Dispatch on an [`IntOperand`]: for each variant, invoke the caller's
// `$action!` macro with three arguments — `($rust_ty, $sign, $rhs_value)`.
// `$sign` is the literal token `unsigned` or `signed`, letting `$action!`
// match on it to specialize the body (e.g. bitwise ops reject signed at
// the language level). `$rhs_value` is an expression of type `$rust_ty`,
// already loaded for slot arms and inlined for imm arms.
//
// Example usage: see [`impl_int_arith!`] / [`impl_int_bitwise!`].
//
// Centralizing the 24-arm fanout in one place keeps each per-op
// dispatcher (`exec_int_add` etc.) at a single invocation.
macro_rules! dispatch_int_operand {
    ($fp:expr, $rhs:expr, $action:ident) => {
        match $rhs {
            IntOperand::SlotU8(off) => $action!(u8, unsigned, read_int::<u8>($fp, *off)),
            IntOperand::SlotU16(off) => $action!(u16, unsigned, read_int::<u16>($fp, *off)),
            IntOperand::SlotU32(off) => $action!(u32, unsigned, read_int::<u32>($fp, *off)),
            IntOperand::SlotU64(off) => $action!(u64, unsigned, read_int::<u64>($fp, *off)),
            IntOperand::SlotU128(off) => $action!(u128, unsigned, read_int::<u128>($fp, *off)),
            IntOperand::SlotU256(off) => $action!(U256, unsigned, read_int::<U256>($fp, *off)),
            IntOperand::SlotI8(off) => $action!(i8, signed, read_int::<i8>($fp, *off)),
            IntOperand::SlotI16(off) => $action!(i16, signed, read_int::<i16>($fp, *off)),
            IntOperand::SlotI32(off) => $action!(i32, signed, read_int::<i32>($fp, *off)),
            IntOperand::SlotI64(off) => $action!(i64, signed, read_int::<i64>($fp, *off)),
            IntOperand::SlotI128(off) => $action!(i128, signed, read_int::<i128>($fp, *off)),
            IntOperand::SlotI256(off) => $action!(I256, signed, read_int::<I256>($fp, *off)),
            IntOperand::ImmU8(v) => $action!(u8, unsigned, *v),
            IntOperand::ImmU16(v) => $action!(u16, unsigned, *v),
            IntOperand::ImmU32(v) => $action!(u32, unsigned, *v),
            IntOperand::ImmU64(v) => $action!(u64, unsigned, *v),
            IntOperand::ImmI8(v) => $action!(i8, signed, *v),
            IntOperand::ImmI16(v) => $action!(i16, signed, *v),
            IntOperand::ImmI32(v) => $action!(i32, signed, *v),
            IntOperand::ImmI64(v) => $action!(i64, signed, *v),
            IntOperand::ImmU128(b) => $action!(u128, unsigned, **b),
            IntOperand::ImmU256(b) => $action!(U256, unsigned, **b),
            IntOperand::ImmI128(b) => $action!(i128, signed, **b),
            IntOperand::ImmI256(b) => $action!(I256, signed, **b),
        }
    };
}

// Generates an `#[inline(never)]` arith dispatcher (`exec_int_add` etc.)
// from a function name, an error variant used when the checked op
// returns `None`, and the checked associated fn to call on the operand
// pair. Marking the dispatcher `#[inline(never)]` keeps the hot
// [`InterpreterContext::step`] loop compact: the per-op type fanout
// (12 widths × 2 operand kinds) lives in the out-of-line function and
// only inflates the i-cache for that op when it actually runs.
//
// Example usage:
//   impl_int_arith!(exec_int_add, ArithmeticUnderOverflow { op: ArithOp::Add }, checked_add);
#[rustfmt::skip]
macro_rules! impl_int_arith {
    ($fn_name:ident, $variant:ident $body:tt, $method:ident) => {
        /// # Safety
        /// `fp` is the current frame pointer; `op`'s slot offsets are
        /// in-bounds (enforced by the verifier).
        #[inline(never)]
        unsafe fn $fn_name(fp: *mut u8, op: &IntBinaryOp) -> VMResult<()> {
            unsafe {
                macro_rules! exec {
                    ($ty: ty,$_sign: tt,$rhs: expr) => {{
                        let lhs_val: $ty = read_int::<$ty>(fp, op.lhs);
                        let rhs_val: $ty = $rhs;
                        let result: $ty = <$ty>::$method(lhs_val, rhs_val)
                            .ok_or_else(|| VMInternalError::new(RuntimeError::$variant $body))?;
                        write_int::<$ty>(fp, op.dst, result);
                    }};
                }
                dispatch_int_operand!(fp, &op.rhs, exec);
                Ok(())
            }
        }
    };
}

// Each error message notes the abort condition. Signed arith can
// underflow on `Add` (e.g. `i8::MIN + (-1)`) as well as overflow on `Sub`,
// so both are reported as "under/overflow" to keep the message accurate
// for either.
impl_int_arith!(
    exec_int_add,
    ArithmeticUnderOverflow { op: ArithOp::Add },
    checked_add
);
impl_int_arith!(
    exec_int_sub,
    ArithmeticUnderOverflow { op: ArithOp::Sub },
    checked_sub
);
impl_int_arith!(
    exec_int_mul,
    ArithmeticUnderOverflow { op: ArithOp::Mul },
    checked_mul
);
// Generates a division dispatcher. `checked_div` / `checked_rem` return
// `None` both for a zero divisor and for signed `MIN / -1`; the divisor
// tells the two apart.
//
// `#[rustfmt::skip]`: see [`impl_int_arith!`].
#[rustfmt::skip]
macro_rules! impl_int_div {
    ($fn_name:ident, $op:expr, $method:ident) => {
        /// # Safety
        /// See [`exec_int_add`].
        #[inline(never)]
        unsafe fn $fn_name(fp: *mut u8, op: &IntBinaryOp) -> VMResult<()> {
            unsafe {
                macro_rules! exec {
                    ($ty: ty,$_sign: tt,$rhs: expr) => {{
                        let lhs_val: $ty = read_int::<$ty>(fp, op.lhs);
                        let rhs_val: $ty = $rhs;
                        let result: $ty = <$ty>::$method(lhs_val, rhs_val)
                            .ok_or_else(|| {
                                VMInternalError::new(if rhs_val == <$ty>::default() {
                                    RuntimeError::DivisionByZero { op: $op }
                                } else {
                                    RuntimeError::DivisionOverflow { op: $op }
                                })
                            })?;
                        write_int::<$ty>(fp, op.dst, result);
                    }};
                }
                dispatch_int_operand!(fp, &op.rhs, exec);
                Ok(())
            }
        }
    };
}

impl_int_div!(exec_int_div, ArithOp::Div, checked_div);
impl_int_div!(exec_int_mod, ArithOp::Mod, checked_rem);

// Generates an `#[inline(never)]` bitwise dispatcher. Same shape as
// [`impl_int_arith!`] but uses an infix `$bop` (one of `&`, `|`, `^`) and
// rejects signed operands at the interpreter level — bitwise on signed
// integers is undefined in Move and would also fail to compile against
// [`I256`], which doesn't implement the Rust bit operators.
//
// `#[rustfmt::skip]`: nested `macro_rules! exec` uses literal
// `unsigned` / `signed` tokens that confuse rustfmt's indenter.
#[rustfmt::skip]
macro_rules! impl_int_bitwise {
    ($fn_name:ident, $base_op:expr, $bop:tt) => {
        /// # Safety
        /// See [`exec_int_add`].
        #[inline(never)]
        unsafe fn $fn_name(fp: *mut u8, op: &IntBinaryOp) -> VMResult<()> {
            unsafe {
                macro_rules! exec {
                    ($ty:ty, unsigned, $rhs:expr) => {{
                        let lhs_val: $ty = read_int::<$ty>(fp, op.lhs);
                        let rhs_val: $ty = $rhs;
                        let result: $ty = lhs_val $bop rhs_val;
                        write_int::<$ty>(fp, op.dst, result);
                    }};
                    ($ty:ty, signed, $rhs:expr) => {{
                        let _ = $rhs;
                        invariant_violation!(OperationNotSupportedForType {
                            op: $base_op,
                            signedness: Signedness::Signed,
                        });
                    }};
                }
                dispatch_int_operand!(fp, &op.rhs, exec);
                Ok(())
            }
        }
    };
}

impl_int_bitwise!(exec_int_bit_and, ArithOp::BitAnd, &);
impl_int_bitwise!(exec_int_bit_or, ArithOp::BitOr, |);
impl_int_bitwise!(exec_int_bit_xor, ArithOp::BitXor, ^);

// Dispatch on a shift op's lhs type. Centralizes the 12-arm fanout so
// `impl_int_shift!` can stay a one-invocation generator. Native widths
// shift by `u32`; [`U256`]'s `Shl`/`Shr` impls require `Self` for the rhs,
// so its arm passes `u256_from_u8($shift_amount)` instead. Signed arms
// fall through to a `signed` action arm so the caller can bail.
macro_rules! dispatch_shift_lhs_ty {
    ($ty:expr, $shift_amount:expr, $action:ident) => {
        match $ty {
            IntTy::U8 => $action!(u8, unsigned, $shift_amount as u32),
            IntTy::U16 => $action!(u16, unsigned, $shift_amount as u32),
            IntTy::U32 => $action!(u32, unsigned, $shift_amount as u32),
            IntTy::U64 => $action!(u64, unsigned, $shift_amount as u32),
            IntTy::U128 => $action!(u128, unsigned, $shift_amount as u32),
            IntTy::U256 => $action!(U256, unsigned, u256_from_u8($shift_amount)),
            IntTy::I8 => $action!(i8, signed, 0u32),
            IntTy::I16 => $action!(i16, signed, 0u32),
            IntTy::I32 => $action!(i32, signed, 0u32),
            IntTy::I64 => $action!(i64, signed, 0u32),
            IntTy::I128 => $action!(i128, signed, 0u32),
            IntTy::I256 => $action!(I256, signed, 0u32),
        }
    };
}

// Generates a shift dispatcher (`exec_int_shl` / `exec_int_shr`). Same
// shape as [`impl_int_arith!`] / [`impl_int_bitwise!`]: a nested `exec!`
// macro defines the per-type body once, and [`dispatch_shift_lhs_ty!`]
// fans it out over the 12 [`IntTy`] arms.
//
// The shift amount is always `u8` in Move and is range-checked here
// against `op.ty.bit_width()`. The `signed` arms raise an invariant
// violation; the verifier rejects them ahead of time.
// `#[rustfmt::skip]` on the outer macro: the nested `macro_rules! exec`
// uses literal `unsigned` / `signed` tokens in its arms, which confuses
// rustfmt into over-indenting every arm past the first. Skipping the
// whole macro keeps the body readable.
#[rustfmt::skip]
macro_rules! impl_int_shift {
    ($fn_name:ident, $base_op:expr, $bop:tt) => {
        /// # Safety
        /// See [`exec_int_add`].
        #[inline(never)]
        unsafe fn $fn_name(fp: *mut u8, op: &IntShiftOp) -> VMResult<()> {
            unsafe {
                let shift_amount: u8 = match &op.rhs {
                    ShiftOperand::SlotU8(off) => read_u8(fp, *off),
                    ShiftOperand::ImmU8(v) => *v,
                };
                let bit_width = op.ty.bit_width() as u32;
                if (shift_amount as u32) >= bit_width {
                    return Err(VMInternalError::new(RuntimeError::ShiftAmountOutOfRange {
                        op: $base_op,
                        ty: op.ty,
                        shift_amount,
                        bit_width,
                    }));
                }
                macro_rules! exec {
                    ($ty:ty, unsigned, $shift_val:expr) => {{
                        let lhs_val: $ty = read_int::<$ty>(fp, op.lhs);
                        let result: $ty = lhs_val $bop $shift_val;
                        write_int::<$ty>(fp, op.dst, result);
                    }};
                    ($_ty:ty, signed, $_shift_val:expr) => {{
                        invariant_violation!(OperationNotSupportedForType {
                            op: $base_op,
                            signedness: Signedness::Signed,
                        });
                    }};
                }
                dispatch_shift_lhs_ty!(op.ty, shift_amount, exec);
                Ok(())
            }
        }
    };
}

impl_int_shift!(exec_int_shl, ArithOp::Shl, <<);
impl_int_shift!(exec_int_shr, ArithOp::Shr, >>);

/// # Safety
/// See [`exec_int_add`].
#[inline(never)]
unsafe fn exec_int_negate(fp: *mut u8, op: &IntNegateOp) -> VMResult<()> {
    unsafe {
        macro_rules! exec {
            ($ty:ty) => {{
                let src_val: $ty = read_int::<$ty>(fp, op.src);
                let result: $ty = <$ty>::checked_neg(src_val).ok_or_else(|| {
                    VMInternalError::new(RuntimeError::NegateMinOverflow { ty: op.ty })
                })?;
                write_int::<$ty>(fp, op.dst, result);
            }};
        }
        match op.ty {
            IntTy::I8 => exec!(i8),
            IntTy::I16 => exec!(i16),
            IntTy::I32 => exec!(i32),
            IntTy::I64 => exec!(i64),
            IntTy::I128 => exec!(i128),
            IntTy::I256 => exec!(I256),
            IntTy::U8 | IntTy::U16 | IntTy::U32 | IntTy::U64 | IntTy::U128 | IntTy::U256 => {
                invariant_violation!(OperationNotSupportedForType {
                    op: ArithOp::Negate,
                    signedness: Signedness::Unsigned,
                });
            },
        }
        Ok(())
    }
}

// Helper macro to dispatch based on an [`IntTy`] tag.
macro_rules! dispatch_int_ty {
    ($ty:expr, $action:ident) => {
        match $ty {
            IntTy::U8 => $action!(u8),
            IntTy::U16 => $action!(u16),
            IntTy::U32 => $action!(u32),
            IntTy::U64 => $action!(u64),
            IntTy::U128 => $action!(u128),
            IntTy::U256 => $action!(U256),
            IntTy::I8 => $action!(i8),
            IntTy::I16 => $action!(i16),
            IntTy::I32 => $action!(i32),
            IntTy::I64 => $action!(i64),
            IntTy::I128 => $action!(i128),
            IntTy::I256 => $action!(I256),
        }
    };
}

/// Executes an `IntCast` operation. Handles all possible pairs of integer types.
///
/// # Safety
///
/// Same as [`exec_int_add`].
#[inline(never)]
unsafe fn exec_int_cast(fp: *mut u8, op: &IntCastOp) -> VMResult<()> {
    unsafe {
        macro_rules! cast_from {
            ($src_ty:ty) => {{
                let src_val: $src_ty = read_int::<$src_ty>(fp, op.src);
                macro_rules! cast_to {
                    ($dst_ty: ty) => {{
                        let result: $dst_ty = <$dst_ty>::try_from(src_val).map_err(|_| {
                            RuntimeError::CastOutOfRange {
                                from: op.from,
                                to: op.to,
                                value: ReportedIntValue::from(src_val),
                            }
                        })?;
                        write_int::<$dst_ty>(fp, op.dst, result);
                    }};
                }
                dispatch_int_ty!(op.to, cast_to);
            }};
        }
        dispatch_int_ty!(op.from, cast_from);
        Ok(())
    }
}

/// Reads `lhs` at `rhs`'s concrete type and returns `op(lhs, rhs)`; the
/// comparison is signed iff that type is signed.
///
/// # Safety
/// See [`exec_int_add`].
#[inline(never)]
unsafe fn int_cmp_bool(fp: *mut u8, lhs: FrameOffset, op: CmpKind, rhs: &IntOperand) -> bool {
    unsafe {
        macro_rules! exec {
            ($ty:ty, $_sign:tt, $rhs:expr) => {{
                let lhs_val: $ty = read_int::<$ty>(fp, lhs);
                let rhs_val: $ty = $rhs;
                match op {
                    CmpKind::Lt => lhs_val < rhs_val,
                    CmpKind::Le => lhs_val <= rhs_val,
                    CmpKind::Gt => lhs_val > rhs_val,
                    CmpKind::Ge => lhs_val >= rhs_val,
                    CmpKind::Eq => lhs_val == rhs_val,
                    CmpKind::Neq => lhs_val != rhs_val,
                }
            }};
        }
        dispatch_int_operand!(fp, rhs, exec)
    }
}

// ---------------------------------------------------------------------------
// Interpreter loop
// ---------------------------------------------------------------------------

impl InterpreterContext<'_> {
    /// Charges `amount` units at a jump, a call, or the entry of a run. Every
    /// loop iteration and every recursion passes one of these.
    #[inline(always)]
    fn charge_gas(&mut self, amount: u64) -> VMResult<()> {
        Ok(self.gas_meter.charge(amount)?)
    }

    /// Shared body of the conditional `Jump*` micro-ops: charge the chosen
    /// edge's cost, then jump to `target` or fall through to the next pc.
    #[inline(always)]
    fn cond_branch(
        &mut self,
        cond: bool,
        target: CodeOffset,
        gas_taken: u64,
        gas_fallthrough: u64,
        regs: &mut VMRegisters,
    ) -> VMResult<()> {
        if cond {
            self.charge_gas(gas_taken)?;
            regs.pc = target.into();
        } else {
            self.charge_gas(gas_fallthrough)?;
            regs.pc += 1;
        }
        Ok(())
    }

    /// Returns the stack trace of the last run: the callers of the frame where
    /// execution stopped, most recent first. Empty after a successful run or a
    /// failure in the root frame. Read through [`CompletedCall`] or
    /// [`CallError`], whose borrow keeps the stack unchanged.
    fn stack_trace(&self) -> VMResult<Vec<CallFrame>> {
        // SAFETY: `self.registers` are idle (the root frame) or name the frame
        // the last run ended in, and nothing writes the stack between the end
        // of a run and the next `build_call`, which resets them. Every function
        // the chain names lives as long as the execution guard: the root by
        // `build_call`'s signature, callees because the loader owns them.
        unsafe { walk_stack_trace(&self.stack, self.registers) }
    }

    /// Checks every heap guard after [`Self::run`] returns, even on error. This
    /// catches guard damage after the last collection. A guard error takes
    /// precedence over the call's result.
    #[cold]
    #[inline(never)]
    fn run_checking_heap_guards(&mut self) -> VMResult<RuntimeStatus> {
        let result = self.run();
        check_heap_guards(&self.heap)?;
        result
    }

    fn run(&mut self) -> VMResult<RuntimeStatus> {
        if self.registers.is_idle() {
            invariant_violation!(Unreachable(
                "run on an idle context: no call was prepared".to_string()
            ));
        }

        // Hoist the VM registers into a local so the dispatch loop keeps
        // them in CPU registers rather than reloading from `self.registers`
        // each iteration.
        let mut regs = self.registers;
        let result = self.dispatch_loop(&mut regs);
        // Save the final registers on every outcome so `stack_trace` can
        // traverse the caller frames after execution stops.
        self.registers = regs;
        // A failing micro-op leaves `regs.pc` on itself, so `regs` names the
        // instruction that failed. An error keeps the first location attached
        // to it, so this fills in only the errors that were not already
        // located.
        result.map_err(|err| locate_bytecode_failure(err, regs))
    }

    /// The instruction dispatch loop.
    ///
    /// `regs` is borrowed rather than moved so `run` can read the failing
    /// program counter afterwards.
    #[inline(always)]
    fn dispatch_loop(&mut self, regs: &mut VMRegisters) -> VMResult<RuntimeStatus> {
        // Charge the entry function's entry block before any of its instructions run.
        let entry_gas = unsafe { regs.func.as_ref() }.entry_gas;
        self.charge_gas(entry_gas)?;

        Ok(loop {
            // SAFETY: Current function is always a valid, non-null pointer because
            // it is derived from function reference (e.g., entrypoint) or when
            // executing a call instruction, which stores a valid pointer.
            let func = unsafe { regs.func.as_ref() };

            let code = func.code.ops();

            if regs.pc >= code.len() {
                invariant_violation!(PcOutOfBounds {
                    pc: regs.pc,
                    func_name: func.name().to_string(),
                    code_len: code.len(),
                });
            }

            let fp = regs.fp;
            let instr = &code[regs.pc];

            // SAFETY: fp points into the interpreter's linear stack; all byte
            // offsets are within the current frame (enforced by the bytecode
            // compiler). Heap pointers read from the frame are kept valid by GC.
            unsafe {
                // TODO(perf): explore faster dispatch -- super-instructions (fuse
                // common sequences like load+compare+branch), threaded/computed-goto
                // dispatch, and copy-and-patch JIT.
                match *instr {
                    // ----- Control flow (set pc explicitly, return early) -----
                    MicroOp::CallByName {
                        module_id,
                        func_name,
                        ty_args,
                    } => {
                        // TODO(perf): full flow should be like this:
                        //
                        //   1. IC lookup:
                        //      - Hit:  return pointer,
                        //      - Miss: goto 2.
                        //   2. target = load_function(...)
                        //   3. IC insert target
                        //   4. Patching:
                        //      If can patch caller, try it, keeping the
                        //      checked or exempt form (see the "Calls and
                        //      return" section of `MicroOp`).
                        // A load failure propagates unlocated and is attributed
                        // to this call instruction like any other failure. This
                        // is deliberately unlike V1, which names the caller's
                        // module without an offset.
                        let target = self.load_function(module_id, func_name, ty_args)?;
                        // Error precedence: reentrancy, stack overflow.
                        //
                        // TODO(cleanup): `enter` can move into `push_call_frame_at`
                        // after the stack and gas checks, replacing the three
                        // call-site enters. Stack overflow would then be reported
                        // before reentrancy, unlike the V1 VM.
                        //
                        // TODO(metering): the callee's entry block is charged after
                        // the reentrancy check. Determine whether out-of-gas or
                        // dispatch errors should take precedence when call gas
                        // is calibrated.
                        self.reentrancy
                            .enter(func.module_id(), target, false)
                            .map_err(|err| locate_rejected_call(err, fp))?;
                        self.push_call_frame(func, regs, target, FrameFlag::Checked)?;
                        continue;
                    },
                    MicroOp::CallByNameExempt {
                        module_id,
                        func_name,
                        ty_args,
                    } => {
                        let target = self.load_function(module_id, func_name, ty_args)?;
                        debug_assert!(
                            target.module_id() == func.module_id() && !target.has_module_lock,
                            "CallByNameExempt at a call site the reentrancy checker must observe"
                        );
                        self.push_call_frame(func, regs, target, FrameFlag::Unchecked)?;
                        continue;
                    },
                    MicroOp::CallByPtr { ptr } => {
                        let callee = ptr.as_ref_unchecked();
                        // Error precedence: reentrancy, stack overflow. The
                        // metering note at `CallByName` applies here too.
                        self.reentrancy
                            .enter(func.module_id(), callee, false)
                            .map_err(|err| locate_rejected_call(err, fp))?;
                        self.push_call_frame(func, regs, callee, FrameFlag::Checked)?;
                        continue;
                    },
                    MicroOp::CallByPtrExempt { ptr } => {
                        let callee = ptr.as_ref_unchecked();
                        // Skips the reentrancy checker, so only a
                        // `CallByNameExempt` site may be patched to it.
                        debug_assert!(
                            callee.module_id() == func.module_id() && !callee.has_module_lock,
                            "CallByPtrExempt at a call site the reentrancy checker must observe"
                        );
                        self.push_call_frame(func, regs, callee, FrameFlag::Unchecked)?;
                        continue;
                    },

                    MicroOp::CallNative {
                        native_idx,
                        ty_args,
                        ref abi,
                    } => {
                        // On abort, halt; otherwise native success falls through to
                        // the common tail, which advances the pc by one.
                        //
                        // A failure here is left unlocated, so it is blamed on this
                        // instruction: a native has no bytecode of its own to name.
                        let aborted =
                            self.exec_call_native(func, *regs, native_idx, ty_args, abi)?;
                        if let Some((code, message)) = aborted {
                            // Attribute the abort to the native's own module
                            // (not the caller's, which `regs.func` names here)
                            // — the same rule as a Move-level abort.
                            let location = match self.natives.name_by_idx(native_idx) {
                                Some(name) => native_abort_location(name)?,
                                None => invariant_violation!(NativeIdxOutOfBounds {
                                    idx: native_idx.0,
                                    registry_size: self.natives.len(),
                                }),
                            };
                            break RuntimeStatus::Aborted {
                                code,
                                message,
                                location,
                                offset: None,
                            };
                        }
                    },

                    MicroOp::JumpNotZeroU64 {
                        target,
                        src,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, src) != 0,
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpNotZeroByte {
                        target,
                        src,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        // Read as `u8` only to test against zero; the byte's sign is
                        // irrelevant.
                        self.cond_branch(
                            read_u8(fp, src) != 0,
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpZeroByte {
                        target,
                        src,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        // Read as `u8` only to test against zero; the byte's sign is
                        // irrelevant.
                        self.cond_branch(
                            read_u8(fp, src) == 0,
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpIntCmp(ref op) => {
                        self.cond_branch(
                            int_cmp_bool(fp, op.lhs, op.op, &op.rhs),
                            op.target,
                            op.gas_taken,
                            op.gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpValueCmp(ref op) => {
                        // Operands are the aggregate values at their slots; a
                        // vector slot holds a pointer read through to its heap data.
                        let a = fp.add(op.lhs.into());
                        let b = fp.add(op.rhs.into());
                        let eq = value_cmp::equals(self.loader.guard(), a, b, op.ty)?;
                        self.cond_branch(
                            eq ^ op.negate,
                            op.target,
                            op.gas_taken,
                            op.gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpValueRefCmp(ref op) => {
                        // Operands are references; read through the fat pointers to
                        // obtain the operand data pointers.
                        let (lb, lo) = read_fat_ptr(fp, op.lhs);
                        let (rb, ro) = read_fat_ptr(fp, op.rhs);
                        let eq = value_cmp::equals(
                            self.loader.guard(),
                            lb.add(lo as usize),
                            rb.add(ro as usize),
                            op.ty,
                        )?;
                        self.cond_branch(
                            eq ^ op.negate,
                            op.target,
                            op.gas_taken,
                            op.gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpGreaterEqualU64Imm {
                        target,
                        src,
                        imm,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, src) >= imm,
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpLessU64Imm {
                        target,
                        src,
                        imm,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, src) < imm,
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpGreaterU64Imm {
                        target,
                        src,
                        imm,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, src) > imm,
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpLessEqualU64Imm {
                        target,
                        src,
                        imm,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, src) <= imm,
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpLessU64 {
                        target,
                        lhs,
                        rhs,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, lhs) < read_u64(fp, rhs),
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpGreaterEqualU64 {
                        target,
                        lhs,
                        rhs,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, lhs) >= read_u64(fp, rhs),
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::JumpNotEqualU64 {
                        target,
                        lhs,
                        rhs,
                        gas_taken,
                        gas_fallthrough,
                    } => {
                        self.cond_branch(
                            read_u64(fp, lhs) != read_u64(fp, rhs),
                            target,
                            gas_taken,
                            gas_fallthrough,
                            regs,
                        )?;
                        continue;
                    },

                    MicroOp::Jump { target, gas } => {
                        self.charge_gas(gas)?;
                        regs.pc = target.into();
                        continue;
                    },

                    MicroOp::Return => {
                        let caller = saved_caller_ptr(fp);
                        if caller.is_null() {
                            break RuntimeStatus::Success;
                        }
                        let (pc, flag) = saved_return_pc(fp);
                        if flag == FrameFlag::Checked {
                            self.reentrancy.exit(func)?;
                        }
                        let meta = fp.sub(FRAME_METADATA_SIZE);
                        // SAFETY: We have just checked that the saved function
                        // pointer is non-null.
                        regs.func = NonNull::new_unchecked(caller as *mut Function);
                        regs.pc = pc;
                        regs.fp = read_ptr(meta, META_SAVED_FP_OFFSET);
                        if let Some(seed) = self.perturb.poison_seed() {
                            let caller = &*caller;
                            let returns_end = func
                                .return_slots
                                .iter()
                                .map(|slot| {
                                    usize::from(slot.offset).saturating_add(slot.size as usize)
                                })
                                .max()
                                .unwrap_or(0);
                            // Return slot offsets are relative to the callee's
                            // frame, which starts where the caller's ends.
                            let start = caller.frame_size().saturating_add(returns_end);
                            // SAFETY: `regs` now name the live caller frame,
                            // and the range ends with its extended frame,
                            // which is in the stack. The call takes
                            // `&mut self`, so no reference derived from
                            // `self`, including one into the stack, is live
                            // across it.
                            self.poison_callee_range(
                                caller,
                                regs.fp,
                                start,
                                caller.extended_frame_size,
                                seed,
                            )?;
                        }
                        continue;
                    },

                    MicroOp::Abort { code } => {
                        let code = read_u64(fp, code);
                        break RuntimeStatus::Aborted {
                            code,
                            message: None,
                            location: abort_location(func.module_id()),
                            offset: bytecode_origin(func, regs.pc),
                        };
                    },

                    MicroOp::AbortMsg { code, message } => {
                        let code = read_u64(fp, code);
                        let vec_ptr = read_ptr(fp, message);
                        let len = read_vec_len(vec_ptr) as usize;
                        let message = if len == 0 {
                            String::new()
                        } else {
                            // TODO(metering): charge gas for abort message bytes.
                            if len > ABORT_MESSAGE_SIZE_LIMIT {
                                return Err(VMInternalError::new(
                                    RuntimeError::AbortMessageTooLong {
                                        len,
                                        max: ABORT_MESSAGE_SIZE_LIMIT,
                                    },
                                ));
                            }
                            // SAFETY: `vec_ptr` is non-null for non-zero lengths
                            // and points at a heap vector with `len` initialized
                            // bytes at `VEC_DATA_OFFSET`.
                            let data = vec_ptr.add(VEC_DATA_OFFSET);
                            String::from_utf8(std::slice::from_raw_parts(data, len).to_vec())
                                .map_err(|err| RuntimeError::InvalidAbortMessage {
                                    cause: err.utf8_error(),
                                })?
                        };
                        break RuntimeStatus::Aborted {
                            code,
                            message: Some(message),
                            location: abort_location(func.module_id()),
                            offset: bytecode_origin(func, regs.pc),
                        };
                    },

                    // ----- Arithmetic -----
                    MicroOp::StoreImm1 { dst, imm } => write_u8(fp, dst, imm),
                    MicroOp::StoreImm2 { dst, ref imm } => write_int::<[u8; 2]>(fp, dst, *imm),
                    MicroOp::StoreImm4 { dst, ref imm } => write_int::<[u8; 4]>(fp, dst, *imm),
                    MicroOp::StoreImm8 { dst, ref imm } => write_int::<[u8; 8]>(fp, dst, *imm),
                    MicroOp::StoreImm16 { dst, ref imm } => write_int::<[u8; 16]>(fp, dst, **imm),
                    MicroOp::StoreImm32 { dst, ref imm } => write_int::<[u8; 32]>(fp, dst, **imm),
                    MicroOp::StoreImmVec { dst, idx } => {
                        self.exec_store_imm_vec(*regs, dst, idx)?;
                    },

                    // Add
                    MicroOp::AddU64 { dst, lhs, rhs } => {
                        checked_binop_u64(fp, dst, lhs, rhs, u64::checked_add).ok_or(
                            RuntimeError::ArithmeticOverflow {
                                op: ArithOp::Add,
                                ty: IntTy::U64,
                            },
                        )?
                    },
                    MicroOp::AddU64Imm { dst, src, imm } => {
                        checked_imm_op_u64(fp, dst, src, imm, u64::checked_add).ok_or(
                            RuntimeError::ArithmeticOverflow {
                                op: ArithOp::Add,
                                ty: IntTy::U64,
                            },
                        )?
                    },

                    // Sub
                    MicroOp::SubU64 { dst, lhs, rhs } => {
                        checked_binop_u64(fp, dst, lhs, rhs, u64::checked_sub).ok_or(
                            RuntimeError::ArithmeticUnderflow {
                                op: ArithOp::Sub,
                                ty: IntTy::U64,
                            },
                        )?
                    },
                    MicroOp::SubU64Imm { dst, src, imm } => {
                        checked_imm_op_u64(fp, dst, src, imm, u64::checked_sub).ok_or(
                            RuntimeError::ArithmeticUnderflow {
                                op: ArithOp::Sub,
                                ty: IntTy::U64,
                            },
                        )?
                    },
                    // dst = imm - src, so flip the operand order.
                    MicroOp::RSubU64Imm { dst, src, imm } => {
                        checked_imm_op_u64(fp, dst, src, imm, |s, i| u64::checked_sub(i, s))
                            .ok_or_else(|| {
                                VMInternalError::new(RuntimeError::ArithmeticUnderflow {
                                    op: ArithOp::Sub,
                                    ty: IntTy::U64,
                                })
                            })?
                    },

                    // Mul
                    MicroOp::MulU64 { dst, lhs, rhs } => {
                        checked_binop_u64(fp, dst, lhs, rhs, u64::checked_mul).ok_or(
                            RuntimeError::ArithmeticOverflow {
                                op: ArithOp::Mul,
                                ty: IntTy::U64,
                            },
                        )?
                    },
                    MicroOp::MulU64Imm { dst, src, imm } => {
                        checked_imm_op_u64(fp, dst, src, imm, u64::checked_mul).ok_or(
                            RuntimeError::ArithmeticOverflow {
                                op: ArithOp::Mul,
                                ty: IntTy::U64,
                            },
                        )?
                    },

                    // Div / Mod
                    MicroOp::DivU64 { dst, lhs, rhs } => {
                        checked_binop_u64(fp, dst, lhs, rhs, u64::checked_div)
                            .ok_or(RuntimeError::DivisionByZero { op: ArithOp::Div })?
                    },
                    // INVARIANT: lowering guarantees `imm != 0`; zero divisors
                    // use the checked `IntDiv`.
                    MicroOp::DivU64Imm { dst, src, imm } => {
                        debug_assert!(imm != 0, "DivU64Imm: imm must be non-zero");
                        imm_op_u64(fp, dst, src, imm, |s, i| s / i)
                    },
                    MicroOp::ModU64 { dst, lhs, rhs } => {
                        checked_binop_u64(fp, dst, lhs, rhs, u64::checked_rem)
                            .ok_or(RuntimeError::DivisionByZero { op: ArithOp::Mod })?
                    },
                    // INVARIANT: lowering guarantees `imm != 0`; zero divisors
                    // use the checked `IntMod`.
                    MicroOp::ModU64Imm { dst, src, imm } => {
                        debug_assert!(imm != 0, "ModU64Imm: imm must be non-zero");
                        imm_op_u64(fp, dst, src, imm, |s, i| s % i)
                    },

                    // Bitwise (infallible)
                    MicroOp::BitAndU64 { dst, lhs, rhs } => {
                        binop_u64(fp, dst, lhs, rhs, |a, b| a & b)
                    },
                    MicroOp::BitOrU64 { dst, lhs, rhs } => {
                        binop_u64(fp, dst, lhs, rhs, |a, b| a | b)
                    },
                    MicroOp::BitXorU64 { dst, lhs, rhs } => {
                        binop_u64(fp, dst, lhs, rhs, |a, b| a ^ b)
                    },

                    // Shifts
                    MicroOp::ShlU64 { dst, lhs, rhs } => shift_u64(fp, dst, lhs, rhs, |v, s| {
                        v << s
                    })
                    .map_err(|shift_amount| RuntimeError::ShiftAmountOutOfRange {
                        op: ArithOp::Shl,
                        ty: IntTy::U64,
                        shift_amount,
                        bit_width: 64,
                    })?,
                    // INVARIANT: lowering guarantees `imm < 64`; larger shift
                    // amounts use the checked `IntShl`.
                    MicroOp::ShlU64Imm { dst, src, imm } => {
                        debug_assert!(imm < 64, "ShlU64Imm: imm must be < 64");
                        imm_op_u64(fp, dst, src, imm as u64, |s, i| s << i)
                    },
                    MicroOp::ShrU64 { dst, lhs, rhs } => shift_u64(fp, dst, lhs, rhs, |v, s| {
                        v >> s
                    })
                    .map_err(|shift_amount| RuntimeError::ShiftAmountOutOfRange {
                        op: ArithOp::Shr,
                        ty: IntTy::U64,
                        shift_amount,
                        bit_width: 64,
                    })?,
                    // INVARIANT: lowering guarantees `imm < 64`; larger shift
                    // amounts use the checked `IntShr`.
                    MicroOp::ShrU64Imm { dst, src, imm } => {
                        debug_assert!(imm < 64, "ShrU64Imm: imm must be < 64");
                        imm_op_u64(fp, dst, src, imm as u64, |s, i| s >> i)
                    },

                    MicroOp::StoreRandomU64 { dst } => {
                        let val: u64 = self.rng.r#gen();
                        write_u64(fp, dst, val);
                    },

                    MicroOp::ForceGC => {
                        gc_collect!(self, regs.fp, regs.pc, regs.func)?;
                    },

                    MicroOp::Move8 { dst, src } => {
                        // Preserve pointer provenance and uninitialized padding
                        // without requiring 8-byte alignment.
                        copy_8(fp.add(src.into()), fp.add(dst.into()));
                    },

                    MicroOp::Move { dst, src, size } => {
                        // TODO(perf): consider adding a provably non-overlapping variant of this op.
                        // Overlap-safe `copy`: `dst` and `src` may partially overlap.
                        // E.g. the return-value shuffle may move results in the same home region.
                        std::ptr::copy(fp.add(src.into()), fp.add(dst.into()), size as usize);
                    },

                    // ----- Vector instructions -----
                    MicroOp::VecNew { dst } => {
                        write_ptr(fp, dst, std::ptr::null());
                    },

                    MicroOp::VecLen { dst, vec_ref } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                        let vec_ptr = read_ptr(ref_base, ref_off as usize);
                        let len = read_vec_len(vec_ptr);
                        write_u64(fp, dst, len);
                    },

                    MicroOp::VecPushBack {
                        vec_ref,
                        elem,
                        elem_size,
                        descriptor_id,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                        let mut vec_ptr = read_ptr(ref_base, ref_off as usize);

                        if vec_ptr.is_null() {
                            vec_ptr = alloc_vec!(
                                self,
                                fp,
                                regs.pc,
                                regs.func,
                                descriptor_id,
                                elem_size,
                                VEC_PUSHBACK_INIT_CAPACITY
                            )?;
                            // Re-read base after potential GC.
                            let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                            write_ptr(ref_base, ref_off as usize, vec_ptr);
                        }

                        let len = read_vec_len(vec_ptr);
                        let total = read_obj_size(vec_ptr) as usize;
                        let cap_in_elems = ((total - OBJECT_HEADER_SIZE - VEC_DATA_OFFSET)
                            / elem_size as usize) as u64;

                        if len >= cap_in_elems {
                            vec_ptr = grow_vec_ref!(
                                self,
                                fp,
                                regs.pc,
                                regs.func,
                                vec_ref.into(),
                                elem_size,
                                len + 1
                            )?;
                        }

                        std::ptr::copy_nonoverlapping(
                            fp.add(elem.into()),
                            vec_elem_ptr(vec_ptr, len, elem_size) as *mut u8,
                            elem_size as usize,
                        );
                        write_u64(vec_ptr, VEC_LENGTH_OFFSET, len + 1);
                    },

                    MicroOp::VecPopBack {
                        dst,
                        vec_ref,
                        elem_size,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                        let vec_ptr = read_ptr(ref_base, ref_off as usize);
                        let len = read_vec_len(vec_ptr);
                        if len == 0 {
                            return Err(VMInternalError::new(RuntimeError::PopFromEmptyVector));
                        }
                        let new_len = len - 1;
                        std::ptr::copy_nonoverlapping(
                            vec_elem_ptr(vec_ptr, new_len, elem_size),
                            fp.add(dst.into()),
                            elem_size as usize,
                        );
                        write_u64(vec_ptr, VEC_LENGTH_OFFSET, new_len);
                        if self.perturb.heap_dead() {
                            // SAFETY: the popped slot lies in the vector's
                            // capacity, and its element was copied out.
                            poison_dead_elements(&mut self.heap, vec_ptr, new_len, 1, elem_size);
                        }
                    },

                    MicroOp::VecLoadElem {
                        dst,
                        vec_ref,
                        idx,
                        elem_size,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                        let vec_ptr = read_ptr(ref_base, ref_off as usize);
                        let idx = read_u64(fp, idx);
                        let len = read_vec_len(vec_ptr);
                        if idx >= len {
                            return Err(VMInternalError::new(
                                RuntimeError::VectorIndexOutOfBounds {
                                    op: VecOp::LoadElem,
                                    idx,
                                    len,
                                },
                            ));
                        }
                        std::ptr::copy_nonoverlapping(
                            vec_elem_ptr(vec_ptr, idx, elem_size),
                            fp.add(dst.into()),
                            elem_size as usize,
                        );
                    },

                    MicroOp::VecStoreElem {
                        vec_ref,
                        idx,
                        src,
                        elem_size,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                        let vec_ptr = read_ptr(ref_base, ref_off as usize);
                        let idx = read_u64(fp, idx);
                        let len = read_vec_len(vec_ptr);
                        if idx >= len {
                            return Err(VMInternalError::new(
                                RuntimeError::VectorIndexOutOfBounds {
                                    op: VecOp::StoreElem,
                                    idx,
                                    len,
                                },
                            ));
                        }
                        std::ptr::copy_nonoverlapping(
                            fp.add(src.into()),
                            vec_elem_ptr(vec_ptr, idx, elem_size) as *mut u8,
                            elem_size as usize,
                        );
                    },

                    MicroOp::VecPack(ref op) => {
                        self.exec_vec_pack(*regs, op)?;
                    },

                    MicroOp::VecUnpack(ref op) => {
                        self.exec_vec_unpack(fp, op)?;
                    },

                    MicroOp::VecSwap {
                        vec_ref,
                        idx_a,
                        idx_b,
                        elem_size,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                        let vec_ptr = read_ptr(ref_base, ref_off as usize);
                        let idx_a = read_u64(fp, idx_a);
                        let idx_b = read_u64(fp, idx_b);
                        let len = read_vec_len(vec_ptr);
                        // Indices are checked before the equal-indices no-op.
                        for idx in [idx_a, idx_b] {
                            if idx >= len {
                                return Err(VMInternalError::new(
                                    RuntimeError::VectorIndexOutOfBounds {
                                        op: VecOp::Swap,
                                        idx,
                                        len,
                                    },
                                ));
                            }
                        }
                        // Equal pointers are UB for `swap_nonoverlapping`; distinct
                        // in-bounds indices guarantee disjoint element ranges.
                        if idx_a != idx_b {
                            std::ptr::swap_nonoverlapping(
                                vec_elem_ptr(vec_ptr, idx_a, elem_size) as *mut u8,
                                vec_elem_ptr(vec_ptr, idx_b, elem_size) as *mut u8,
                                elem_size as usize,
                            );
                        }
                    },

                    // ----- Reference (fat pointer) instructions -----
                    MicroOp::VecBorrow {
                        dst,
                        vec_ref,
                        idx,
                        elem_size,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, vec_ref);
                        let vec_ptr = read_ptr(ref_base, ref_off as usize);
                        let idx = read_u64(fp, idx);
                        let len = read_vec_len(vec_ptr);
                        if idx >= len {
                            return Err(VMInternalError::new(
                                RuntimeError::VectorIndexOutOfBounds {
                                    op: VecOp::Borrow,
                                    idx,
                                    len,
                                },
                            ));
                        }
                        let offset = VEC_DATA_OFFSET as u64 + idx * elem_size as u64;
                        write_fat_ptr(fp, dst, vec_ptr, offset);
                    },

                    MicroOp::SlotBorrow { dst, local } => {
                        write_fat_ptr(fp, dst, fp.add(local.into()), 0);
                    },

                    MicroOp::ReadRef { dst, ref_ptr, size } => {
                        let (base, offset) = read_fat_ptr(fp, ref_ptr);
                        let target = base.add(offset as usize);
                        // Overlap-safe `copy`: `dst` and `*ref` may alias.
                        std::ptr::copy(target, fp.add(dst.into()), size as usize);
                    },

                    MicroOp::WriteRef { ref_ptr, src, size } => {
                        let (base, offset) = read_fat_ptr(fp, ref_ptr);
                        let target = base.add(offset as usize);
                        // Overlap-safe `copy`: `src` and `*ref` may alias.
                        std::ptr::copy(fp.add(src.into()), target, size as usize);
                    },

                    MicroOp::DeriveRefOffsetImm {
                        dst_ref,
                        src_ref,
                        offset,
                    } => {
                        let (base, src_off) = read_fat_ptr(fp, src_ref);
                        write_fat_ptr(fp, dst_ref, base, src_off + offset as u64);
                    },

                    MicroOp::ReadRefOffset {
                        dst,
                        ref_ptr,
                        offset,
                        size,
                    } => {
                        let (base, ref_off) = read_fat_ptr(fp, ref_ptr);
                        let target = base.add(ref_off as usize + offset as usize);
                        // Overlap-safe `copy`: `dst` and `*ref` may alias.
                        std::ptr::copy(target, fp.add(dst.into()), size as usize);
                    },

                    MicroOp::WriteRefOffset {
                        ref_ptr,
                        offset,
                        src,
                        size,
                    } => {
                        let (base, ref_off) = read_fat_ptr(fp, ref_ptr);
                        let target = base.add(ref_off as usize + offset as usize);
                        // Overlap-safe `copy`: `src` and `*ref` may alias.
                        std::ptr::copy(fp.add(src.into()), target, size as usize);
                    },

                    // ----- Heap object instructions (structs and enums) -----
                    MicroOp::HeapNew { dst, descriptor_id } => {
                        let ptr = alloc_obj!(self, fp, regs.pc, regs.func, descriptor_id)?;
                        write_ptr(fp, dst, ptr);
                    },

                    MicroOp::HeapMoveFrom8 {
                        dst,
                        heap_ptr,
                        offset,
                    } => {
                        let obj_ptr = read_ptr(fp, heap_ptr);
                        // The value may contain pointers or uninitialized
                        // padding and need not be 8-aligned.
                        copy_8(obj_ptr.add(offset as usize), fp.add(dst.into()));
                    },

                    MicroOp::HeapMoveFrom {
                        dst,
                        heap_ptr,
                        offset,
                        size,
                    } => {
                        let obj_ptr = read_ptr(fp, heap_ptr);
                        std::ptr::copy_nonoverlapping(
                            obj_ptr.add(offset as usize),
                            fp.add(dst.into()),
                            size as usize,
                        );
                    },

                    MicroOp::HeapMoveTo8 {
                        heap_ptr,
                        offset,
                        src,
                    } => {
                        let obj_ptr = read_ptr(fp, heap_ptr);
                        // The value may contain pointers or uninitialized
                        // padding and need not be 8-aligned.
                        copy_8(fp.add(src.into()), obj_ptr.add(offset as usize));
                    },

                    MicroOp::HeapMoveToImm8 {
                        heap_ptr,
                        offset,
                        imm,
                    } => {
                        let obj_ptr = read_ptr(fp, heap_ptr);
                        // The destination may be unaligned. `imm` contains
                        // initialized integer bytes, so a typed store is valid.
                        (obj_ptr.add(offset as usize) as *mut u64).write_unaligned(imm);
                    },

                    MicroOp::HeapMoveTo {
                        heap_ptr,
                        offset,
                        src,
                        size,
                    } => {
                        let obj_ptr = read_ptr(fp, heap_ptr);
                        std::ptr::copy_nonoverlapping(
                            fp.add(src.into()),
                            obj_ptr.add(offset as usize),
                            size as usize,
                        );
                    },

                    MicroOp::HeapBorrow {
                        dst,
                        obj_ref,
                        offset,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, obj_ref);
                        let obj_ptr = read_ptr(ref_base, ref_off as usize);
                        // Unlike vectors, heap objects are never null — they
                        // are always allocated by HeapNew before being borrowed.
                        debug_assert!(!obj_ptr.is_null(), "HeapBorrow: null object pointer");
                        write_fat_ptr(fp, dst, obj_ptr, offset as u64);
                    },

                    MicroOp::PackClosure(ref op) => {
                        self.exec_pack_closure(*regs, op)?;
                    },
                    MicroOp::CallClosure(ref op) => {
                        *regs = self.exec_call_closure(func, *regs, op)?;
                        continue;
                    },

                    MicroOp::IntAdd(ref op) => exec_int_add(fp, op)?,
                    MicroOp::IntSub(ref op) => exec_int_sub(fp, op)?,
                    MicroOp::IntMul(ref op) => exec_int_mul(fp, op)?,
                    MicroOp::IntDiv(ref op) => exec_int_div(fp, op)?,
                    MicroOp::IntMod(ref op) => exec_int_mod(fp, op)?,
                    MicroOp::IntBitAnd(ref op) => exec_int_bit_and(fp, op)?,
                    MicroOp::IntBitOr(ref op) => exec_int_bit_or(fp, op)?,
                    MicroOp::IntBitXor(ref op) => exec_int_bit_xor(fp, op)?,
                    MicroOp::IntShl(ref op) => exec_int_shl(fp, op)?,
                    MicroOp::IntShr(ref op) => exec_int_shr(fp, op)?,
                    MicroOp::IntNegate(ref op) => exec_int_negate(fp, op)?,
                    MicroOp::IntCast(ref op) => exec_int_cast(fp, op)?,

                    // Each resource op checks reentrancy before touching storage,
                    // so a rejected access reads nothing.
                    //
                    // TODO(metering): charge resource IO and execution gas after
                    // the reentrancy check.
                    MicroOp::Exists { addr, ty, dst } => {
                        self.reentrancy.check_resource_access(ty)?;
                        let address = read_account_address(fp, addr);
                        let group = self.resource_group_of(ty)?;
                        let exists = self.read_write_set.exists(
                            self.resource_provider,
                            &InMemoryStorageKey::resource(address, ty),
                            group,
                        )?;
                        write_bool(fp, dst, exists);
                    },

                    MicroOp::BorrowGlobal { addr, ty, dst } => {
                        self.reentrancy.check_resource_access(ty)?;
                        let address = read_account_address(fp, addr);
                        let group = self.resource_group_of(ty)?;
                        let ptr = self.read_write_set.borrow_global(
                            self.resource_provider,
                            &InMemoryStorageKey::resource(address, ty),
                            group,
                        )?;
                        // A reference is a 16-byte fat pointer; the borrow points
                        // at the start of the resource, so the offset half is 0.
                        write_fat_ptr(fp, dst, ptr.as_ptr(), 0);
                    },

                    MicroOp::BorrowGlobalMut { addr, ty, dst } => {
                        self.reentrancy.check_resource_access(ty)?;
                        let address = read_account_address(fp, addr);
                        let group = self.resource_group_of(ty)?;
                        let key = InMemoryStorageKey::resource(address, ty);
                        let ptr = match self.read_write_set.try_borrow_global_mut(
                            self.resource_provider,
                            &key,
                            group,
                        )? {
                            EntryPtr::Writable(ptr) => ptr,
                            EntryPtr::NonWritable(ptr) => {
                                let ptr = self.deep_copy(*regs, ptr)?;
                                self.read_write_set.commit_borrow_global_mut(&key, ptr);
                                ptr
                            },
                        };
                        // A reference is a 16-byte fat pointer; the borrow points
                        // at the start of the resource, so the offset half is 0.
                        write_fat_ptr(fp, dst, ptr.as_ptr(), 0);
                    },

                    MicroOp::MoveFrom { addr, ty, dst } => {
                        self.reentrancy.check_resource_access(ty)?;
                        let address = read_account_address(fp, addr);
                        let group = self.resource_group_of(ty)?;
                        let key = InMemoryStorageKey::resource(address, ty);
                        let entry_ptr = self.read_write_set.try_move_from(
                            self.resource_provider,
                            &key,
                            group,
                        )?;
                        let ptr = match entry_ptr {
                            EntryPtr::Writable(ptr) => ptr,
                            EntryPtr::NonWritable(ptr) => {
                                let ptr = self.deep_copy(*regs, ptr)?;
                                self.read_write_set.commit_move_from(&key);
                                ptr
                            },
                        };
                        write_ptr(fp, dst, ptr.as_ptr());
                    },

                    MicroOp::MoveTo {
                        signer_ref,
                        ty,
                        src,
                    } => {
                        self.reentrancy.check_resource_access(ty)?;
                        // Dereference the `&signer` to obtain the 32-byte publishing address
                        let (base, offset) = read_fat_ptr(fp, signer_ref);
                        let address = read_account_address(base, offset as usize);
                        let Some(ptr) = NonNull::new(read_ptr(fp, src)) else {
                            invariant_violation!(MoveToNullSource);
                        };
                        let group = self.resource_group_of(ty)?;

                        self.read_write_set.move_to(
                            self.resource_provider,
                            &InMemoryStorageKey::resource(address, ty),
                            group,
                            ptr,
                        )?;
                    },
                    MicroOp::IntCmp(ref op) => {
                        let result = int_cmp_bool(fp, op.lhs, op.op, &op.rhs);
                        write_u8(fp, op.dst, result as u8);
                    },
                    MicroOp::ValueCmp(ref op) => {
                        // Operands are the aggregate values at their slots; a
                        // vector slot holds a pointer read through to its heap data.
                        let a = fp.add(op.lhs.into());
                        let b = fp.add(op.rhs.into());
                        let eq = value_cmp::equals(self.loader.guard(), a, b, op.ty)?;
                        write_bool(fp, op.dst, eq ^ op.negate);
                    },
                    MicroOp::ValueRefCmp(ref op) => {
                        // Operands are references; read through the fat pointers to
                        // obtain the operand data pointers.
                        let (lb, lo) = read_fat_ptr(fp, op.lhs);
                        let (rb, ro) = read_fat_ptr(fp, op.rhs);
                        let eq = value_cmp::equals(
                            self.loader.guard(),
                            lb.add(lo as usize),
                            rb.add(ro as usize),
                            op.ty,
                        )?;
                        write_bool(fp, op.dst, eq ^ op.negate);
                    },
                    MicroOp::BoolNot { dst, src } => write_bool(fp, dst, !read_bool(fp, src)),
                    MicroOp::BoolAnd { dst, lhs, rhs } => {
                        let left = read_bool(fp, lhs);
                        let right = read_bool(fp, rhs);
                        write_bool(fp, dst, left && right)
                    },
                    MicroOp::BoolOr { dst, lhs, rhs } => {
                        let left = read_bool(fp, lhs);
                        let right = read_bool(fp, rhs);
                        write_bool(fp, dst, left || right)
                    },
                    MicroOp::EnumTestTag {
                        dst,
                        enum_ref,
                        variant,
                    } => {
                        // Deref the enum fat pointer to the heap object, then read the tag.
                        let (ref_base, ref_off) = read_fat_ptr(fp, enum_ref);
                        let obj_ptr = read_ptr(ref_base, ref_off as usize);
                        let tag = read_enum_tag(obj_ptr);
                        write_bool(fp, dst, tag == variant);
                    },

                    MicroOp::EnumBorrowVariantFieldByTag {
                        dst,
                        enum_ref,
                        ref offsets,
                    } => {
                        // The field reference written to `dst` is a fat pointer
                        // pairing the heap object with the tag-selected offset.
                        let (obj_ptr, offset) = variant_field_loc(fp, enum_ref, offsets)?;
                        write_fat_ptr(fp, dst, obj_ptr, offset as u64);
                    },

                    MicroOp::EnumCheckVariant { enum_ptr, variant } => {
                        // `enum_ptr` is the heap-pointer value; runtime error if
                        // its tag is not the expected variant.
                        let obj_ptr = read_ptr(fp, enum_ptr);
                        let tag = read_enum_tag(obj_ptr);
                        if tag != variant {
                            return Err(VMInternalError::new(RuntimeError::EnumVariantMismatch {
                                tag,
                            }));
                        }
                    },

                    MicroOp::EnumNew {
                        dst,
                        descriptor_id,
                        variant,
                    } => {
                        let obj_ptr = alloc_obj!(self, fp, regs.pc, regs.func, descriptor_id)?;
                        // No safe point between the allocation and these
                        // non-allocating writes: stamp the tag through the fresh
                        // pointer, then publish it to `dst`.
                        write_enum_tag(obj_ptr, variant);
                        write_ptr(fp, dst, obj_ptr);
                    },

                    MicroOp::HeapReadOffset {
                        dst,
                        obj_ref,
                        offset,
                        size,
                    } => {
                        // Deref the fat pointer to the heap object, then copy
                        // the bytes at the static offset directly (no tag
                        // dispatch).
                        let (ref_base, ref_off) = read_fat_ptr(fp, obj_ref);
                        let obj_ptr = read_ptr(ref_base, ref_off as usize);
                        // Non-overlapping: `dst` is a stack-region slot, the
                        // source is heap-object bytes.
                        std::ptr::copy_nonoverlapping(
                            obj_ptr.add(offset as usize),
                            fp.add(dst.into()),
                            size as usize,
                        );
                    },

                    MicroOp::HeapWriteOffset {
                        obj_ref,
                        offset,
                        src,
                        size,
                    } => {
                        let (ref_base, ref_off) = read_fat_ptr(fp, obj_ref);
                        let obj_ptr = read_ptr(ref_base, ref_off as usize);
                        // Non-overlapping: `src` is a stack-region slot, the
                        // destination is heap-object bytes.
                        std::ptr::copy_nonoverlapping(
                            fp.add(src.into()),
                            obj_ptr.add(offset as usize),
                            size as usize,
                        );
                    },

                    MicroOp::EnumReadVariantFieldByTag {
                        dst,
                        enum_ref,
                        ref offsets,
                        size,
                    } => {
                        let (obj_ptr, offset) = variant_field_loc(fp, enum_ref, offsets)?;
                        // Non-overlapping: `dst` is a stack-region slot, the
                        // field is heap-object bytes.
                        std::ptr::copy_nonoverlapping(
                            obj_ptr.add(offset as usize),
                            fp.add(dst.into()),
                            size as usize,
                        );
                    },

                    MicroOp::EnumWriteVariantFieldByTag {
                        enum_ref,
                        ref offsets,
                        src,
                        size,
                    } => {
                        let (obj_ptr, offset) = variant_field_loc(fp, enum_ref, offsets)?;
                        // Non-overlapping: `src` is a stack-region slot, the
                        // field is heap-object bytes.
                        std::ptr::copy_nonoverlapping(
                            fp.add(src.into()),
                            obj_ptr.add(offset as usize),
                            size as usize,
                        );
                    },

                    MicroOp::DeepCopyHeapPtrs { base, ref pointers } => {
                        // A shallow copy left the slots at `base` pointing to the
                        // source's objects. Deep-copy each non-null pointee in
                        // place so the two Move values can be mutated
                        // independently. Null slots stay null.
                        //
                        // TODO(metering): the IR-level cost of the materializing
                        // instruction charges only the shallow byte move, not this
                        // heap-graph copy. Change charging to reflect at least the
                        // amount of work done.
                        //
                        // TODO(perf): the materializing op currently emits a byte
                        // move into `base` followed by this in-place fixup that
                        // re-reads from `base`. A fused `src -> dst` deep copy
                        // would drop the separate move and the re-read. It would
                        // need deep-copying variants of `ReadRef`, `Read*Field`,
                        // etc.
                        match pointers {
                            OwnedPointers::OneSlot(off) => {
                                // Copying one root avoids allocating the temporary
                                // vectors used by the batch path.
                                let slot = (base.0 + off) as usize;
                                if let Some(src) = NonNull::new(read_ptr(fp, slot)) {
                                    let new = self.deep_copy(*regs, src)?;
                                    write_ptr(fp, slot, new.as_ptr());
                                }
                            },
                            OwnedPointers::Map(pointers) => {
                                self.exec_deep_copy_map(*regs, base, pointers)?;
                            },
                        }
                    },
                }
            }

            regs.pc += 1;
        })
    }

    /// Allocates vector from constant pool and writes data pointer into `dst`.
    #[inline(never)]
    fn exec_store_imm_vec(
        &mut self,
        regs: VMRegisters,
        dst: FrameOffset,
        idx: ConstantPoolIndex,
    ) -> VMResult<()> {
        // SAFETY: `regs.func` points to the live, currently-executing function.
        let module_id = unsafe { regs.func.as_ref() }.module_id();
        let (ty, bytes) = self.load_constant(module_id, idx)?;

        // SAFETY: `dst` is a verified 8-byte frame slot for a vector pointer
        // and is writable (no aliasing to the heap).
        unsafe {
            let dst = regs.fp.add(usize::from(dst));
            deserialize_or_gc(
                &mut self.heap,
                self.loader.guard(),
                ty,
                bytes,
                dst,
                &mut self.read_write_set,
                &self.root_pool,
                &self.extensions,
                regs.fp,
                crate::heap::TopFrame::Function {
                    func: regs.func,
                    pc: regs.pc,
                },
            )
        }
    }

    /// Allocates the vector at exact capacity in a single allocation, writes
    /// the length, copies each source element from the frame, and writes the
    /// heap pointer to `op.dst`. Any GC runs inside the allocation, before the
    /// fp-relative element reads, so those reads see post-GC pointers.
    ///
    /// # Safety
    ///
    /// - `regs.fp` is the current frame pointer.
    /// - `op.dst` and each `op.srcs` slot are in-bounds for the current frame.
    // Outlined to keep the dispatch loop small: an inlined body here adds to
    // the register pressure that competes for `fp`'s register across the loop.
    #[inline(never)]
    unsafe fn exec_vec_pack(&mut self, regs: VMRegisters, op: &VecPackOp) -> VMResult<()> {
        let fp = regs.fp;
        let count = op.srcs.len() as u64;
        // TODO(perf): `alloc_vec!` zero-fills the whole allocation, but every
        // payload byte is overwritten below before the op returns and no GC can
        // intervene afterwards. A fully-initialized-payload alloc variant would
        // avoid the dead memset. Padding needs to be carefully considered for
        // the optimization.
        let vec_ptr = alloc_vec!(
            self,
            fp,
            regs.pc,
            regs.func,
            op.descriptor_id,
            op.elem_size,
            count
        )?;
        unsafe {
            write_u64(vec_ptr, VEC_LENGTH_OFFSET, count);
            for (elem_idx, src) in op.srcs.iter().enumerate() {
                // Non-overlapping: the source is a frame slot, the destination
                // is in the freshly-allocated heap vector — disjoint regions.
                std::ptr::copy_nonoverlapping(
                    fp.add((*src).into()),
                    vec_elem_ptr(vec_ptr, elem_idx as u64, op.elem_size) as *mut u8,
                    op.elem_size as usize,
                );
            }
            write_ptr(fp, op.dst, vec_ptr);
        }
        Ok(())
    }

    /// Checks that the vector's length equals `op.dsts.len()` — erroring on a
    /// mismatch; then copies each element into its destination slot. A null
    /// `src` is the empty vector: it unpacks cleanly when `dsts` is empty and
    /// fails the length check otherwise.
    ///
    /// # Safety
    ///
    /// - `fp` is the current frame pointer.
    /// - `op.src` and each `op.dsts` slot are in-bounds for the current frame.
    unsafe fn exec_vec_unpack(&mut self, fp: *mut u8, op: &VecUnpackOp) -> VMResult<()> {
        unsafe {
            let vec_ptr = read_ptr(fp, op.src);
            let expected = op.dsts.len() as u64;
            let actual = read_vec_len(vec_ptr);
            if actual != expected {
                return Err(VMInternalError::new(
                    RuntimeError::VecUnpackLengthMismatch { expected, actual },
                ));
            }
            for (elem_idx, dst) in op.dsts.iter().enumerate() {
                // Non-overlapping: the source is a heap vector element, the
                // destination is a frame slot — disjoint regions.
                std::ptr::copy_nonoverlapping(
                    vec_elem_ptr(vec_ptr, elem_idx as u64, op.elem_size),
                    fp.add((*dst).into()),
                    op.elem_size as usize,
                );
            }
        }
        Ok(())
    }

    /// Deep-copy the value tree rooted at the specified source into the
    /// local heap. Returns the data-region pointer of the freshly-allocated
    /// root copy.
    ///
    /// # Safety
    ///
    /// Source must point to the data region of a live object whose header is
    /// at `src - OBJECT_HEADER_SIZE`.
    unsafe fn deep_copy(&mut self, regs: VMRegisters, root: NonNull<u8>) -> VMResult<NonNull<u8>> {
        // SAFETY: by this function's contract `root` points to a live object.
        unsafe {
            deep_copy_or_gc(
                &mut self.heap,
                self.loader.guard(),
                &mut self.read_write_set,
                &self.root_pool,
                &self.extensions,
                regs.fp,
                TopFrame::Function {
                    func: regs.func,
                    pc: regs.pc,
                },
                root,
            )
        }
    }

    /// Deep-copies each non-null root in the map and writes the copied roots back
    /// to their frame slots. Keeping this out of line limits the size of the
    /// one-slot dispatch path.
    ///
    /// # Safety
    ///
    /// Each slot at `base + offset` must be aligned and writable in the current
    /// frame. It must contain null or a pointer to the data of a live heap object.
    /// The well-formedness checker validates bounds and alignment. The specializer
    /// guarantees the slot contents.
    #[inline(never)]
    unsafe fn exec_deep_copy_map(
        &mut self,
        regs: VMRegisters,
        base: FrameOffset,
        pointers: &PointerMap,
    ) -> VMResult<()> {
        let fp = regs.fp;
        let capacity = pointers.slots().len();
        let mut live_offsets: Vec<usize> = Vec::with_capacity(capacity);
        let mut sources: Vec<NonNull<u8>> = Vec::with_capacity(capacity);
        // Only nested entries need space in the traversal work list.
        let mut pending = Vec::new();
        pointers
            .for_each_slot(
                self.loader.guard(),
                base.0 as usize,
                &mut pending,
                |offset| -> Result<(), RuntimeError> {
                    // SAFETY: the caller guarantees that `offset` names an
                    // aligned, initialized pointer slot in the current frame.
                    if let Some(src) = NonNull::new(unsafe { read_ptr(fp, offset) }) {
                        live_offsets.push(offset);
                        sources.push(src);
                    }
                    Ok(())
                },
            )
            .map_err(VMInternalError::new)?;
        // SAFETY: by the caller's contract, each non-null slot points to the
        // data of a live object. No collection has run since we read the slots.
        let copies = unsafe { self.deep_copy_batch(regs, &sources) }?;
        for (&offset, new) in live_offsets.iter().zip(copies) {
            // SAFETY: GC can move heap objects, but the aligned frame slot
            // we read at this offset remains writable.
            unsafe { write_ptr(fp, offset, new.as_ptr()) };
        }
        Ok(())
    }

    /// Deep-copy each of `sources` into the local heap, returning the new root
    /// pointers in the same order.
    ///
    /// # Safety
    ///
    /// Every `source` must point to the data region of a live object whose
    /// header is at `source - OBJECT_HEADER_SIZE`.
    unsafe fn deep_copy_batch(
        &mut self,
        regs: VMRegisters,
        sources: &[NonNull<u8>],
    ) -> VMResult<Vec<NonNull<u8>>> {
        // SAFETY: by this function's contract every source is a live object.
        unsafe {
            deep_copy_batch_or_gc(
                &mut self.heap,
                self.loader.guard(),
                &mut self.read_write_set,
                &self.root_pool,
                &self.extensions,
                regs.fp,
                TopFrame::Function {
                    func: regs.func,
                    pc: regs.pc,
                },
                sources,
            )
        }
    }

    /// Implementation of `MicroOp::PackClosure`.
    ///
    /// Allocates a closure heap object and a paired `ClosureCapturedData`
    /// (Materialized) heap object, copies captured values from the caller's
    /// frame into the captured data object, and writes the closure pointer
    /// to `op.dst`.
    ///
    /// For non-capturing closures the captured-data allocation is skipped
    /// and `captured_data_ptr` is left null.
    ///
    /// For capturing closures, two allocations happen. The closure object
    /// is rooted in the [`RootPool`] immediately after its own allocation
    /// and stays rooted across the captured-data allocation, so any GC
    /// triggered by the second allocation preserves the closure (even
    /// before it's written to `op.dst`) and relocates our local pointer.
    ///
    // TODO(perf): swap the generic [`RootPool`] machinery here for a
    // `Heap::reserve(n)` API that pre-secures headroom for both
    // allocations so the second `alloc_obj` can never trigger GC.
    // The pool is still justified for native functions but is overkill for
    // the 2-allocation case here and costs us a handle construction /
    // pointer reload.
    //
    // TODO(correctness): V1 fails with `VM_MAX_VALUE_DEPTH_REACHED` when the
    // packed closure would be deeper than its value depth limit. Nothing bounds
    // the depth here, so closures nested past it can be built, written, and
    // then fail to decode.
    ///
    /// # Safety
    ///
    /// - `regs.fp` is the current frame pointer.
    /// - Each `op.captured` slot is in-bounds for the current frame (the
    ///   verifier checks this).
    /// - The closure descriptor must trace `CLOSURE_CAPTURED_DATA_PTR_OFFSET`
    ///   so a frame root holding the closure keeps its captured data live.
    #[inline(never)]
    unsafe fn exec_pack_closure(&mut self, regs: VMRegisters, op: &PackClosureOp) -> VMResult<()> {
        let fp = regs.fp;
        unsafe {
            // Fast path: non-capturing closure. Skip the second allocation
            // and leave `captured_data_ptr` as the zeroed/null value written
            // by `alloc_obj`. No pinning needed — only one allocation.
            if op.captured.is_empty() {
                let closure = alloc_obj!(self, fp, regs.pc, regs.func, CLOSURE_DESCRIPTOR_ID)?;
                write_closure_func_ref_and_mask(closure, &op.func_ref, op.persistent, op.mask);
                write_ptr(fp, op.dst, closure);
                return Ok(());
            }

            // Capturing path: allocate the closure object, root it, then
            // allocate and populate the captured-data object.
            //
            // The closure has a null `captured_data_ptr` between the two
            // allocations — safe for GC to see (null heap pointers are
            // skipped). Rooting keeps the closure live across the second
            // allocation and lets GC update the rooted slot in-place if
            // the object is relocated.
            let closure_ptr = alloc_obj!(self, fp, regs.pc, regs.func, CLOSURE_DESCRIPTOR_ID)?;
            // SAFETY: `alloc_obj!` returns a live, freshly-allocated object.
            let closure_root = self.root_pool.root_object(closure_ptr);

            write_closure_func_ref_and_mask(
                closure_root.ptr(),
                &op.func_ref,
                op.persistent,
                op.mask,
            );

            // SAFETY: the verifier guarantees `captured_data_descriptor_id`
            // is `Some` whenever `captured` is non-empty. The values-region
            // size comes from the op, not the descriptor (see `PackClosureOp`).
            let captured_desc_id = op
                .captured_data_descriptor_id
                .expect("verifier ensures Some when captured is non-empty");
            let captured_data = alloc_captured_data!(
                self,
                fp,
                regs.pc,
                regs.func,
                op.values_size,
                captured_desc_id
            )?;
            *captured_data.add(CAPTURED_DATA_TAG_OFFSET) = CAPTURED_DATA_TAG_MATERIALIZED;
            // Persist the exact values-region size; the object header records
            // only the alignment-rounded allocation size.
            write_u32(
                captured_data,
                CAPTURED_DATA_VALUES_SIZE_OFFSET,
                op.values_size,
            );
            write_u32(captured_data, CAPTURED_DATA_BLOB_SIZE_OFFSET, 0);
            let Some(captured_layout_id) = op.captured_layout_id else {
                invariant_violation!(Unreachable(
                    "PackClosure: captured values have no layout".to_string()
                ));
            };
            write_u32(
                captured_data,
                CAPTURED_DATA_LAYOUT_ID_OFFSET,
                captured_layout_id.as_u32(),
            );

            // Captured values are laid out at their natural alignment within
            // the values region (see `next_captured_value_offset`), matching the
            // descriptor's pointer offsets and the call-site read layout.
            let mut cursor = 0usize;
            for slot in &op.captured {
                let (offset, next) =
                    next_captured_value_offset(cursor, slot.size as usize, slot.align as usize);
                std::ptr::copy_nonoverlapping(
                    fp.add(slot.offset.into()),
                    captured_data.add(CAPTURED_DATA_VALUES_OFFSET + offset),
                    slot.size as usize,
                );
                cursor = next;
            }

            let closure = closure_root.ptr();
            write_ptr(closure, CLOSURE_CAPTURED_DATA_PTR_OFFSET, captured_data);
            write_ptr(fp, op.dst, closure);

            Ok(())
        }
    }

    /// Implementation of `MicroOp::CallClosure`.
    ///
    /// Reads the closure at `op.closure_src`, interleaves its captured
    /// values with the provided arguments into the callee's parameter
    /// region using the mask and the callee's `param_slots` (each
    /// argument lands at its parameter's natural-aligned offset), then
    /// performs the standard call protocol.
    ///
    /// Handles both `ClosureFuncRef::Resolved` and `Unresolved` targets — the
    /// latter resolved lazily via the loader on first call, then memoized into
    /// the closure object as `Resolved` so repeat calls take the fast path.
    /// Captures that are still wire bytes are decoded once, before the callee's
    /// frame is written.
    ///
    /// # Safety
    ///
    /// - `func` is the currently executing function (caller).
    /// - `regs` carries the caller's VM registers.
    /// - `op.closure_src` holds a non-null heap pointer to a valid closure
    ///   object.
    /// - The callee's `param_slots` list has one (offset, size) entry per
    ///   declared parameter; the last entry's `offset + size` equals
    ///   `callee.param_region_size`.
    /// - The captured values in the captured-data object are packed in
    ///   param order and their sizes match the corresponding `param_slots`
    ///   entries (enforced by `PackClosure`).
    #[inline(never)]
    unsafe fn exec_call_closure(
        &mut self,
        func: &Function,
        mut regs: VMRegisters,
        op: &CallClosureOp,
    ) -> VMResult<VMRegisters> {
        let fp = regs.fp;
        unsafe {
            let closure = read_ptr(fp, op.closure_src);
            if closure.is_null() {
                invariant_violation!(NullClosure);
            }
            // Guard the func-pointer cast below against a non-closure pointer.
            let descriptor_id = read_descriptor(closure);
            if descriptor_id != CLOSURE_DESCRIPTOR_ID.0 {
                invariant_violation!(ClosureSrcNotClosure { descriptor_id });
            }

            // Decode `ClosureFuncRef`: `Resolved` carries a baked-in function
            // pointer; `Unresolved` carries a symbolic `(module, name, ty_args)`
            // identity resolved lazily.
            let func_tag = *closure.add(CLOSURE_FUNC_REF_OFFSET + FUNC_REF_TAG_OFFSET);
            let payload = read_ptr(closure, CLOSURE_FUNC_REF_OFFSET + FUNC_REF_PAYLOAD_OFFSET);
            if payload.is_null() {
                invariant_violation!(NullFuncRefInClosure);
            }
            let (callee, resolved_now): (&Function, bool) = match func_tag {
                FUNC_REF_TAG_RESOLVED => (&*(payload as *const Function), false),
                FUNC_REF_TAG_UNRESOLVED => {
                    // Deliberately left unlocated, so the failure is blamed on
                    // this instruction rather than on the calling frame.
                    let func_ref = &*(payload as *const FunctionRef);
                    let func = self.load_closure_target(
                        func_ref.module_id,
                        func_ref.func_name,
                        func_ref.ty_args,
                    )?;
                    (func, true)
                },
                other => invariant_violation!(InvalidClosureFuncRefTag { tag: other }),
            };

            // Re-read `closure` from its frame slot (a GC root): if resolution
            // relocated the heap, the slot holds the moved object while the
            // local `closure` above would dangle. A `Resolved` closure re-reads
            // the same pointer.
            let closure = read_ptr(fp, op.closure_src);
            let mask = read_closure_mask(closure);
            let captured_data = read_ptr(closure, CLOSURE_CAPTURED_DATA_PTR_OFFSET);

            // Callee-dependent validation runs once, on the first resolution of
            // an `Unresolved` closure. Once it and the captures' checks pass,
            // the resolved pointer is memoized into the closure object
            // (flipping it to `Resolved`), so later calls of the same closure
            // value skip both the loader and these checks. An already-`Resolved`
            // closure was validated earlier — by the verifier at pack time, or
            // by this block on a prior call — and its captured data is
            // immutable, so re-validation is unnecessary.
            if resolved_now {
                let num_params = callee.param_slots.len();
                // The mask must not reference parameters the resolved callee
                // lacks, or the captured-read cursor below would desync.
                if mask
                    .max_captured()
                    .is_some_and(|max_captured| max_captured >= num_params)
                {
                    invariant_violation!(ClosureMaskExceedsParams {
                        mask: mask.bits(),
                        num_params
                    });
                }
                // A closure marked persistent, as every closure read from
                // storage is, must call a persistent function. Only those have
                // signatures frozen across upgrades, so any other target could
                // disagree with the stored captures.
                if read_closure_persistent(closure) && !callee.is_persistent {
                    return Err(stored_closure_target_not_persistent(callee));
                }
                // A closure decoded from bytes can name a function whose
                // signature differs from the type it was decoded as. Slots
                // carry no type tags, so the call would then read and write
                // values under the wrong types.
                check_closure_signature(callee, mask, op.closure_ty)?;
            }

            let captured_data = if mask == ClosureMask::empty() {
                captured_data
            } else {
                if captured_data.is_null() {
                    invariant_violation!(NullCapturedData);
                }
                match *captured_data.add(CAPTURED_DATA_TAG_OFFSET) {
                    CAPTURED_DATA_TAG_MATERIALIZED => {
                        // A packed closure carries its captures' layouts, so a
                        // lazily-resolved callee can be checked against them
                        // element-wise. The `Resolved` path was checked by the
                        // verifier at pack time, and captured data is
                        // immutable, so the check runs once.
                        if resolved_now {
                            self.check_packed_captures(callee, mask, captured_data)?;
                        }
                        captured_data
                    },
                    // Decoded by an earlier call, from this same callee's
                    // parameters.
                    CAPTURED_DATA_TAG_MATERIALIZED_RAW => captured_data,
                    // Still wire bytes. Decoding allocates, which is why
                    // `CallClosure` is an allocating op, and it happens before
                    // anything is written at `new_fp`.
                    CAPTURED_DATA_TAG_RAW => {
                        self.materialize_closure_captures(regs, callee, mask, op.closure_src)?
                    },
                    tag => invariant_violation!(InvalidCapturedDataTag { tag }),
                }
            };

            if resolved_now {
                // Memoize, now that every check has passed: bake the resolved
                // function pointer into the closure and flip the tag to
                // `Resolved`. The func-ref payload is not GC-traced and
                // `FunctionPtr` is a stable leaked address, so this survives
                // heap relocation exactly like a closure packed as `Resolved`.
                // Decoding the captures may have collected, so the closure is
                // re-read from its frame slot.
                let closure = read_ptr(fp, op.closure_src);
                write_ptr(
                    closure,
                    CLOSURE_FUNC_REF_OFFSET + FUNC_REF_PAYLOAD_OFFSET,
                    callee as *const Function as *mut u8,
                );
                *closure.add(CLOSURE_FUNC_REF_OFFSET + FUNC_REF_TAG_OFFSET) = FUNC_REF_TAG_RESOLVED;
            }

            // Walk the callee's parameters, interleaving captured values
            // (from the captured-data object, packed sequentially in
            // parameter order) with provided arguments (from the caller's
            // frame).
            //
            // TODO(perf): replace this interleaving scheme with one where the
            // specializer pre-writes provided arguments into the callee's
            // parameter region at the call site (densely packed, in
            // parameter order — exactly the same codegen as a regular
            // call), and `CallClosure` then walks parameter positions
            // backwards patching captured values in. This eliminates the
            // `provided_args` list, makes non-capturing closures skip
            // any copies (every iteration is a no-op move-in-place),
            // and unifies closure call codegen with direct call codegen.
            // See George's pseudocode in PR #19519 review thread.

            // Every closure call is checked. Error precedence: reentrancy,
            // stack overflow.
            self.reentrancy
                .enter(func.module_id(), callee, true)
                .map_err(|err| locate_rejected_call(err, fp))?;

            // Stack-overflow check up front: `push_call_frame_at` skips the
            // check, so we do it here before writing the callee's
            // parameters at `new_fp`.
            let new_fp = self.check_stack_for_call(func, fp, callee.extended_frame_size)?;

            // Captured values are read from the values region at their natural
            // alignment — the same layout `exec_pack_closure` wrote and the
            // descriptor records (see `next_captured_value_offset`).
            //
            // Closure operands use Home slots in the caller's data region, below
            // `new_fp`. Callee parameter writes start at `new_fp`, so they cannot
            // overwrite provided arguments before they are read.
            let mut cursor = 0usize;
            let mut provided_idx = 0usize;
            for (param_idx, pslot) in callee.param_slots.iter().enumerate() {
                let param_size = pslot.size;
                // Destination is the parameter's aligned offset in the callee frame.
                let dst = new_fp.add(pslot.offset.0 as usize);
                if mask.is_captured(param_idx) {
                    let (offset, next) = next_captured_value_offset(
                        cursor,
                        param_size as usize,
                        pslot.align as usize,
                    );
                    std::ptr::copy_nonoverlapping(
                        captured_data.add(CAPTURED_DATA_VALUES_OFFSET + offset),
                        dst,
                        param_size as usize,
                    );
                    cursor = next;
                } else {
                    let Some(slot) = op.provided_args.get(provided_idx) else {
                        invariant_violation!(NotEnoughProvidedArgs);
                    };
                    if slot.size != param_size {
                        invariant_violation!(ClosureArgSizeMismatch {
                            provided_idx,
                            provided_size: slot.size,
                            param_idx,
                            param_size,
                        });
                    }
                    // `copy`, not `copy_nonoverlapping`: a provided source
                    // (below `new_fp`) never overlaps its callee-region
                    // destination today, but the planned pre-write-then-patch
                    // redesign copies in place and needs memmove semantics.
                    std::ptr::copy(fp.add(slot.offset.into()), dst, slot.size as usize);
                    provided_idx += 1;
                }
            }
            let provided = op.provided_args.len();
            if provided_idx != provided {
                invariant_violation!(ClosureArgsCountMismatch {
                    provided,
                    consumed: provided_idx,
                });
            }

            // Standard call protocol: save metadata and switch to the
            // callee frame at the `new_fp` validated above.
            self.push_call_frame_at(func, &mut regs, callee, new_fp, FrameFlag::Checked)?;
            Ok(regs)
        }
    }

    /// Checks a packed closure's captures against the callee just resolved for
    /// it: each capture must have been packed under the layout of the callee's
    /// corresponding parameter. Rejects cross-module signature skew before the
    /// call's copy loop reads the values at the callee's offsets.
    ///
    /// # Safety
    ///
    /// `captured_data` points to a live `Materialized` captured-data object.
    unsafe fn check_packed_captures(
        &self,
        callee: &Function,
        mask: ClosureMask,
        captured_data: *const u8,
    ) -> VMResult<()> {
        let guard = self.loader.guard();
        // SAFETY: a `Materialized` captured-data object carries the layout id
        // of its values at a fixed offset.
        let id =
            LayoutId::from_u32(unsafe { read_u32(captured_data, CAPTURED_DATA_LAYOUT_ID_OFFSET) });
        let Some(LayoutKind::Struct { fields: packed }) = guard.layout(id).map(|l| &l.kind) else {
            invariant_violation!(ClosureCapturedValuesLayoutMissing { id: id.as_u32() });
        };
        let captured = usize::from(mask.captured_count());
        if packed.len() != captured {
            invariant_violation!(ClosureCapturedCountMismatch {
                packed: packed.len(),
                captured,
            });
        }
        for (capture_idx, (param_idx, &param_ty)) in callee
            .param_tys
            .iter()
            .enumerate()
            .filter(|&(param_idx, _)| mask.is_captured(param_idx))
            .enumerate()
        {
            let Some(param_id) = guard.layout_id(param_ty) else {
                invariant_violation!(ClosureCaptureLayoutMissing { capture_idx });
            };
            // Equal ids mean equal layouts, so equal sizes and alignments.
            let packed_id = packed[capture_idx].id;
            if packed_id != param_id {
                invariant_violation!(ClosureCapturedLayoutMismatch {
                    capture_idx,
                    packed_id: packed_id.as_u32(),
                    param_idx,
                    param_id: param_id.as_u32(),
                });
            }
        }
        Ok(())
    }

    /// Decodes a closure's wire-backed captures into a `MaterializedRaw`
    /// captured-data object, stores it on the closure, and returns it.
    ///
    /// Runs once per closure object: the decoded values are laid out from the
    /// callee's parameters, so a later call on the same object reads them
    /// exactly as it reads a packed closure's.
    ///
    /// # Safety
    ///
    /// - `regs` carries the caller's VM registers and `closure_src` is the
    ///   caller frame slot holding the closure.
    /// - That closure's captured data is a live `Raw` object.
    /// - `callee` is the closure's resolved target.
    #[inline(never)]
    unsafe fn materialize_closure_captures(
        &mut self,
        regs: VMRegisters,
        callee: &Function,
        mask: ClosureMask,
        closure_src: FrameOffset,
    ) -> VMResult<*mut u8> {
        let guard = self.loader.guard();

        // The values region is laid out from the callee's parameters. The GC
        // traces exactly the pointers each capture's layout holds, as it does
        // for a packed closure's captures.
        let mut capture_layouts = Vec::with_capacity(usize::from(mask.captured_count()));
        let mut pointers = PointerMapBuilder::new(guard);
        let mut values_size = 0usize;
        for (capture_idx, (param_idx, pslot)) in callee
            .param_slots
            .iter()
            .enumerate()
            .filter(|&(param_idx, _)| mask.is_captured(param_idx))
            .enumerate()
        {
            let ty = callee.param_tys[param_idx];
            let Some(layout_id) = guard.layout_id(ty) else {
                invariant_violation!(ClosureCaptureLayoutMissing { capture_idx });
            };
            let Some(layout) = guard.layout(layout_id) else {
                invariant_violation!(ClosureCaptureLayoutMissing { capture_idx });
            };
            if layout.size != pslot.size || layout.align != pslot.align {
                invariant_violation!(ClosureParamLayoutMismatch {
                    param_idx,
                    layout_size: layout.size,
                    layout_align: layout.align,
                    param_size: pslot.size,
                    param_align: pslot.align,
                });
            }
            let (offset, next) =
                next_captured_value_offset(values_size, pslot.size as usize, pslot.align as usize);
            let offset = u32::try_from(offset).map_err(|_| {
                VMInternalError::new(RuntimeError::AllocationTooLarge { requested: next })
            })?;
            pointers
                .push_value(offset, layout_id)
                .map_err(|err| VMInternalError::new(RuntimeError::from(err)))?;
            capture_layouts.push(layout_id);
            values_size = next;
        }
        let values_size = u32::try_from(values_size).map_err(|_| {
            VMInternalError::new(RuntimeError::AllocationTooLarge {
                requested: values_size,
            })
        })?;
        // TODO(metering): account for cached captured-data descriptors. Different
        // capture masks for the same callee can produce distinct nonempty pointer
        // maps, each with its own descriptor.
        let descriptor_id = guard.publish_captured_data_descriptor(values_size, &pointers.finish());

        // SAFETY: `closure_src` is a GC-traced frame slot holding a live
        // closure; rooting keeps it, and the captured data it points at, live
        // and relocated across the decode's collection.
        let closure_root = unsafe { self.root_pool.root_object(read_ptr(regs.fp, closure_src)) };
        let captured_data = alloc_or_gc(
            &mut self.heap,
            self.loader.guard(),
            &mut self.read_write_set,
            &self.root_pool,
            &self.extensions,
            regs.fp,
            TopFrame::Function {
                func: regs.func,
                pc: regs.pc,
            },
            |heap| {
                // The whole decode re-runs after a collection, so the closure
                // is re-read here rather than above.
                // SAFETY: the root holds a live closure, and a `Raw` closure
                // with captures holds a live captured-data object.
                unsafe {
                    let raw = read_ptr(closure_root.ptr(), CLOSURE_CAPTURED_DATA_PTR_OFFSET);
                    materialize_raw_captures(
                        guard,
                        heap,
                        raw,
                        &capture_layouts,
                        values_size,
                        descriptor_id,
                    )
                }
            },
        )?;

        // SAFETY: the root holds the closure, relocated if the decode
        // collected, and the captured-data slot is at a fixed offset.
        unsafe {
            write_ptr(
                closure_root.ptr(),
                CLOSURE_CAPTURED_DATA_PTR_OFFSET,
                captured_data,
            )
        };
        Ok(captured_data)
    }

    /// Compute the callee's frame pointer and verify the callee's full
    /// frame fits on the stack. Returns the new frame pointer on success.
    ///
    /// # Safety
    ///
    /// `caller` must be the currently executing function and `fp` the
    /// current frame pointer.
    #[inline(always)]
    unsafe fn check_stack_for_call(
        &self,
        caller: &Function,
        fp: *mut u8,
        callee_extended_frame_size: usize,
    ) -> VMResult<*mut u8> {
        // Check the full span before computing the callee frame pointer to
        // avoid forming an out-of-bounds pointer for oversized frames.
        let caller_frame_size = caller.frame_size();
        let span = caller_frame_size.saturating_add(callee_extended_frame_size);
        if !self.stack.contains_range(fp, span) {
            return Err(VMInternalError::new(RuntimeError::StackOverflow));
        }
        // SAFETY: `fp` points into the stack, and the bounds check covers
        // the caller frame and the callee's full extended frame.
        Ok(unsafe { fp.add(caller_frame_size) })
    }

    /// Pushes `callee`'s frame for a call micro-op. Validates the stack first,
    /// then hands off to [`Self::push_call_frame_at`].
    ///
    /// # Safety
    ///
    /// `callee` must point to a valid, live `Function`. `regs` must carry the
    /// caller's VM registers and `caller` be the currently executing
    /// function.
    #[inline(always)]
    unsafe fn push_call_frame(
        &mut self,
        caller: &Function,
        regs: &mut VMRegisters,
        callee: &Function,
        flag: FrameFlag,
    ) -> VMResult<()> {
        let new_fp =
            unsafe { self.check_stack_for_call(caller, regs.fp, callee.extended_frame_size)? };
        unsafe { self.push_call_frame_at(caller, regs, callee, new_fp, flag) }
    }

    /// Pushes `callee`'s frame at `new_fp`, which the caller has already
    /// computed (and ensured the callee's frame fits on the stack).
    ///
    /// # Safety
    ///
    /// In addition to the contract on [`Self::push_call_frame`], `new_fp` must equal
    /// `regs.fp + caller.frame_size()`. The callee's full extended frame
    /// starting at `new_fp` must fit within the stack, as verified by
    /// [`Self::check_stack_for_call`].
    #[inline(always)]
    unsafe fn push_call_frame_at(
        &mut self,
        caller: &Function,
        regs: &mut VMRegisters,
        callee: &Function,
        new_fp: *mut u8,
        flag: FrameFlag,
    ) -> VMResult<()> {
        // Charge the callee's entry block before any of its instructions run.
        self.charge_gas(callee.entry_gas)?;
        // SAFETY: `new_fp` starts the callee's extended frame, which fits on
        // the stack, and `regs` are the caller's, whose frame ends at `new_fp`
        // (this function's contract). `poison_new_frame` takes `&mut self`, so
        // no reference derived from `self`, including one into the stack, is
        // live across it.
        unsafe {
            // Initialize everything beyond the parameters (locals, metadata,
            // callee arg/return region) so pointer slots start as null: under
            // `poison` fill it with poison and null the pointer slots,
            // otherwise zero it if `callee.zero_frame` asks for it.
            // The parameter region (0..param_region_size) was already
            // written by the caller as call arguments.
            if let Some(seed) = self.perturb.poison_seed() {
                self.poison_new_frame(new_fp, callee, Some(caller), seed)?;
            } else if callee.zero_frame {
                let zero_size = callee.extended_frame_size - callee.param_region_size;
                std::ptr::write_bytes(new_fp.add(callee.param_region_size), 0, zero_size);
            }
            // Save the caller's registers into its frame metadata before
            // switching `regs` to the callee.
            self.write_frame_metadata(caller, regs, flag);
        }
        regs.fp = new_fp;
        regs.pc = 0;
        regs.func = NonNull::from(callee);
        Ok(())
    }

    /// Write the calling-convention frame metadata `(saved_pc, saved_fp,
    /// saved_func_ptr)` at the end of the caller's frame. Used by both
    /// regular calls (where it's read back by `Return`) and native calls
    /// (where it lets stack-walking natives traverse the chain).
    ///
    /// # Safety
    ///
    /// `caller` must be the currently executing function and `regs` must carry
    /// the caller's VM registers.
    #[inline(always)]
    unsafe fn write_frame_metadata(&self, caller: &Function, regs: &VMRegisters, flag: FrameFlag) {
        unsafe {
            let meta = regs.fp.add(caller.param_and_local_sizes_sum);
            let flag_bits = match flag {
                FrameFlag::Checked => CHECKED_FRAME_FLAG,
                FrameFlag::Unchecked => 0,
            };
            write_u64(meta, META_SAVED_PC_OFFSET, (regs.pc + 1) as u64 | flag_bits);
            write_ptr(meta, META_SAVED_FP_OFFSET, regs.fp);
            write_ptr(
                meta,
                META_SAVED_FUNC_PTR_OFFSET,
                regs.func.as_ptr() as *const u8,
            );
        }
    }

    /// Dispatch a [`MicroOp::CallNative`].
    ///
    /// # Safety
    ///
    /// `caller` must be the currently executing function and `regs` must carry
    /// the caller's VM registers.
    unsafe fn exec_call_native(
        &mut self,
        caller: &Function,
        regs: VMRegisters,
        native_idx: NativeIdx,
        ty_args: InternedTypeList,
        abi: &NativeABI,
    ) -> VMResult<Option<(u64, Option<String>)>> {
        // Check if we have enough space on the stack to allocate the native's frame.
        let new_fp =
            unsafe { self.check_stack_for_call(caller, regs.fp, abi.total_frame_size() as usize)? };

        // Write frame metadata just like normal calls. This is still needed
        // as some natives may want to inspect the call stack.
        unsafe { self.write_frame_metadata(caller, &regs, FrameFlag::Unchecked) };

        // Initialize only the return bytes beyond the arguments so the native can
        // still read its inputs. Under `poison`, unwritten return bytes are detectable.
        if abi.total_frame_size() > abi.args_end() {
            if let Some(seed) = self.perturb.poison_seed() {
                // The native's frame starts where the caller's frame ends.
                let native_fp_offset = caller.frame_size();
                // SAFETY: `regs.fp` is the frame pointer of `caller`, and
                // `check_stack_for_call` checked that the native's frame, which
                // holds the range, fits on the stack. The call takes
                // `&mut self`, so no reference derived from `self`, including
                // one into the stack, is live across it.
                unsafe {
                    self.poison_callee_range(
                        caller,
                        regs.fp,
                        native_fp_offset.saturating_add(abi.args_end() as usize),
                        native_fp_offset.saturating_add(abi.total_frame_size() as usize),
                        seed,
                    )
                }?;
            } else {
                // SAFETY: `check_stack_for_call` checked that the native's
                // frame, which holds the range, fits on the stack.
                unsafe {
                    std::ptr::write_bytes(
                        new_fp.add(abi.args_end() as usize),
                        0,
                        (abi.total_frame_size() - abi.args_end()) as usize,
                    );
                }
            }
        }

        // The native's own allocations scan GC roots from `self.registers.fp`,
        // so point it at the native frame for the duration of the call, then
        // restore the caller frame.
        let saved_fp = regs.fp;
        self.registers.fp = new_fp;
        let result = {
            let func = self.natives.lookup_by_idx(native_idx).ok_or_else(|| {
                RuntimeError::InvariantViolation(RuntimeInvariantViolation::NativeIdxOutOfBounds {
                    idx: native_idx.0,
                    registry_size: self.natives.len(),
                })
            })?;
            // TODO(cleanup): eventually pass the interpreter context itself rather than
            // unpacking `gas_meter` / `heap` / `read_write_set` (and giving
            // access to the loader + global context). Need to first work out
            // whether that's sound under the context's interior-mutability model
            // — clearer once everything (rws → table natives, gas → all) is
            // wired up.
            let guard = self.loader.guard();
            let loader = LoaderAdapter {
                loader: &self.loader,
                read_set: UnsafeCell::new(&mut self.read_set),
                gas_meter: UnsafeCell::new(&mut self.gas_meter),
            };
            // The adapter is handed over as a `dyn LoaderAccess`, which the
            // lint cannot follow. This is fine: only the native context calls
            // it, and while an adapter method holds a cell it calls only the
            // loader, which has no reference to the adapter or the context.
            #[cfg_attr(dylint_lib = "aptos_lints", allow(unsafe_cell_reborrow))]
            let loader: &dyn LoaderAccess = &loader;
            let ctx = ProductionNativeContext::new(
                new_fp,
                abi,
                view_type_list(ty_args),
                guard,
                self.resource_provider,
                loader,
                &mut self.heap,
                &mut self.read_write_set,
                &self.extensions,
                self.enable_debugging.then_some(&self.stack),
            );
            func(&ctx)
        };
        self.registers.fp = saved_fp;
        if let Some(seed) = self.perturb.poison_seed() {
            if matches!(result, Ok(NativeStatus::Success)) {
                // Return slot offsets are relative to the native's frame,
                // which starts where the caller's frame ends.
                let returns_end = abi
                    .returns()
                    .iter()
                    .map(|slot| (slot.offset as usize).saturating_add(slot.size as usize))
                    .max()
                    .unwrap_or(0);
                let start = caller.frame_size().saturating_add(returns_end);
                // SAFETY: `regs.fp` is the frame pointer of `caller`, and the
                // range ends with its extended frame, which is in the stack.
                // The native call has returned and its context is out of scope,
                // so it holds no borrow of the range. The call takes
                // `&mut self`, so no other reference derived from `self` is
                // live across it either.
                unsafe {
                    self.poison_callee_range(
                        caller,
                        regs.fp,
                        start,
                        caller.extended_frame_size,
                        seed,
                    )
                }?;
            }
        }

        result.map(|status| match status {
            NativeStatus::Success => None,
            NativeStatus::Abort { code, message } => Some((code, message)),
        })
    }
}
