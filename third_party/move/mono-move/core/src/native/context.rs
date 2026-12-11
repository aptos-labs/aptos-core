// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Native function interface — the API surface natives are written against.

use super::{
    extension::NativeExtension,
    value::{Boxed, Opaque, Ref, TableHandle, VMValue, Vector},
};
use crate::{
    interner::InternedModuleId, memory::MemoryRegion, types::InternedType, DescriptorId,
    FormatOptions, VMResult,
};
use core::{cell::RefMut, cmp::Ordering, mem::MaybeUninit};
use move_core_types::{
    account_address::AccountAddress, function::FunctionResolutionError, identifier::IdentStr,
};

/// Trait that native functions are written generic over.
///
/// Native authors should depend only on this trait, never on a concrete
/// implementation. This is to enforce a clearer mental boundary and ensure
/// that natives can work with different VM configurations while still being performant.
///
/// ### Convention on Error Handling
///
/// Methods that return only errors that should be propagated back to the VM
/// should use the return type `VMResult<_>`.
///
/// Methods that return errors that are triggerable by user inputs or the native's
/// own mistakes should use the return type `VMResult<Result<_, CustomError>>` or
/// simply `Result<NativeStatus, CustomError>` if vm internal errors are not possible.
///
/// ### Interior mutability
///
/// All methods take `&self` and the context implementation is expected to manage mutations
/// to its components through interior mutability. This is to allow handle-based value
/// representations that are tied to the lifetime of the native call and can safely survive GC.
//
// TODO(metering): add a gas-charging API (e.g. `charge_gas`). Natives currently meter no
// gas; the gas meter is already plumbed into `ProductionNativeContext`.
pub trait NativeContext {
    /// Number of positional arguments declared by the native's ABI.
    fn num_args(&self) -> usize;

    /// Reads the `i`-th argument from the calling frame. A referenced or
    /// allocated value is rooted for the rest of the call, so it survives GC.
    ///
    /// All arguments must be read before any return value is written; an `arg`
    /// call after a `set_return*` fails.
    ///
    /// It is guaranteed this would use the correct memory offset and size for the access,
    /// but the caller is still responsible for ensuring the correct type is being read.
    ///
    /// # Safety
    ///
    /// `T` must match the slot's Move-level type.
    unsafe fn arg<'a, T: VMValue<'a>>(&'a self, i: usize) -> VMResult<T>;

    /// Number of return slots declared by the native's ABI.
    fn num_returns(&self) -> usize;

    /// In-frame byte size of the `i`-th return slot.
    fn return_size(&self, i: usize) -> VMResult<usize>;

    /// Writes the `i`-th return value into the calling frame. Writing any return
    /// value poisons the context against further argument reads.
    ///
    /// It is guaranteed this would use the correct memory offset and size for the access,
    /// but the caller is still responsible for ensuring the correct type is being written.
    ///
    /// # Safety
    ///
    /// `T` must match the slot's Move-level type.
    unsafe fn set_return<'a, T>(&'a self, i: usize, value: T) -> VMResult<()>
    where
        T: VMValue<'a>;

    /// Writes `bytes` as the in-frame representation of the `i`-th return value.
    /// `bytes.len()` must equal the slot's size. Writing any return value prevents
    /// further argument reads. The representation may contain heap pointers and
    /// uninitialized padding.
    ///
    /// # Safety
    ///
    /// `bytes` must be a valid in-frame representation of the slot's Move-level
    /// type. Any heap pointers it embeds must reference live objects.
    unsafe fn set_return_raw(&self, i: usize, bytes: &[MaybeUninit<u8>]) -> VMResult<()>;

    /// Number of type arguments.
    fn num_ty_args(&self) -> usize;

    /// The `i`-th type argument.
    fn ty_arg(&self, i: usize) -> VMResult<InternedType>;

    /// In-memory byte size of a value of type `ty`. Errors if the type has no
    /// published layout (e.g. an unresolved generic or an unloaded module).
    fn value_size(&self, ty: InternedType) -> VMResult<u32>;

    /// Returns a frame-aligned copy of the `i`-th argument's bytes, padding and
    /// pointer provenance included. Its heap pointers are not GC roots: they are
    /// valid only until the next heap allocation unless relocated through
    /// [`NativeExtension::relocate_roots`].
    fn arg_raw(&self, i: usize) -> VMResult<MemoryRegion>;

    /// Offsets of the `i`-th argument's heap pointers, relative to its start.
    /// Each is a whole, aligned pointer slot of its [`Self::arg_raw`] copy.
    fn arg_ptr_offsets(&self, i: usize) -> VMResult<Vec<u32>>;

    /// Returns the module of the caller of the function that invoked this native,
    /// or `None` if the frame is the entry point (which has no caller).
    fn caller_module(&self) -> Option<InternedModuleId>;

    /// Like `caller_module`, but returns `None` if that caller used a function value.
    fn direct_caller_module(&self) -> Option<InternedModuleId>;

    /// Allocates a `vector<u8>` on the VM heap initialized with `bytes` and
    /// returns a handle to it. The vector stays live for the rest of the
    /// native call.
    fn new_byte_vector<'a>(&'a self, bytes: &[u8]) -> VMResult<Vector<'a, u8>> {
        let vec = self.new_vector_no_pointers(1, bytes.len() as u64, bytes)?;
        // SAFETY: the vector was allocated with element size 1 and no internal
        // pointers, matching the layout of `u8`.
        Ok(unsafe { vec.transmute_unchecked() })
    }

    /// Allocates a `vector<vector<u8>>` on the VM heap holding one inner byte
    /// vector per entry of `items`, and returns a handle to it. The vector and
    /// its elements stay live for the rest of the native call.
    fn new_byte_vector_vector<'a>(
        &'a self,
        items: &[&[u8]],
    ) -> VMResult<Vector<'a, Vector<'a, u8>>>;

    /// Allocates a vector of the specified number of pointer-free elements on
    /// the heap, initialized from already packed in-frame element bytes. These
    /// bytes must be exactly `count * elem_size` bytes long.
    ///
    /// Only valid when the element has no internal heap pointers (for example,
    /// an integer or address).
    fn new_vector_no_pointers<'a>(
        &'a self,
        elem_size: u32,
        count: u64,
        data: &[u8],
    ) -> VMResult<Vector<'a, Opaque>>;

    /// Allocates a zeroed vector of `count` elements on the heap, where
    /// `descriptor` is the vector descriptor for the element type and
    /// `elem_size` its byte stride.
    ///
    /// The length is set to `count`, so the result is a well-formed value whose
    /// elements are all-zero bit patterns. Fill them with
    /// [`Self::vector_write_elements_raw_test_only`] before handing it back to Move.
    fn new_vector<'a>(
        &'a self,
        descriptor: DescriptorId,
        elem_size: u32,
        count: u64,
    ) -> VMResult<Vector<'a, Opaque>>;

    /// Overwrites a vector's elements with `data`, the concatenated flat
    /// encodings of all of them at a stride of `elem_size`, then replaces every
    /// heap pointer inside them with a deep copy, so the vector shares nothing
    /// with wherever `data` came from. Null slots (an empty vector, say) stay
    /// null.
    ///
    /// Reserved for test-only natives: `data` bypasses the type system, so a
    /// production native should build its result through the typed APIs.
    ///
    /// # Safety
    ///
    /// `data` must be a valid representation of the vector's full length in
    /// elements of its element type, must not overlap the VM heap, and every
    /// heap pointer it holds must point at a live object.
    unsafe fn vector_write_elements_raw_test_only(
        &self,
        vector: &Vector<'_, Opaque>,
        elem_size: u32,
        data: &[MaybeUninit<u8>],
    ) -> VMResult<()>;

    /// Moves the elements of `from` at `[removal_position, removal_position + length)`
    /// into `to` at `insert_position`.
    ///
    /// `from` and `to` must be distinct vectors, per Move's reference safety rules.
    ///
    /// Returns `false` when the positions/length fall outside the vectors, which
    /// the caller surfaces as an abort.
    ///
    /// # Safety
    ///
    /// `from` and `to` must reference live, distinct `vector<elem_ty>` values.
    unsafe fn vector_move_range(
        &self,
        from: &Ref<'_, Opaque>,
        removal_position: u64,
        length: u64,
        to: &Ref<'_, Opaque>,
        insert_position: u64,
        elem_ty: InternedType,
    ) -> VMResult<bool>;

    /// BCS-serializes the value of type `ty` stored at `base`, or returns
    /// `None` when V1 refuses to serialize it (e.g., a closure over a function
    /// that is not persistent).
    ///
    /// # Safety
    ///
    /// `base` must point to a fully initialized value of type `ty` that stays
    /// live for the duration of the call.
    unsafe fn bcs_serialize_value(
        &self,
        base: *const u8,
        ty: InternedType,
    ) -> VMResult<Option<Vec<u8>>>;

    /// BCS serialized size of the value of type `ty` stored at `base`, or
    /// `None` when V1 refuses to serialize it.
    ///
    /// # Safety
    ///
    /// `base` must point to a fully initialized value of type `ty` that stays
    /// live for the duration of the call.
    unsafe fn bcs_serialized_size(
        &self,
        base: *const u8,
        ty: InternedType,
    ) -> VMResult<Option<usize>>;

    /// Returns the decoded in-frame representation of `ty`, or `None` if the
    /// decoder rejects the BCS input. Allocation failures, including heap
    /// exhaustion after GC, propagate as VM errors even if later input is
    /// malformed.
    ///
    /// The region may contain uninitialized padding. Read typed fields with
    /// their accessors and copy the full representation with
    /// [`MemoryRegion::as_uninit_slice`]. Never read the full region as `&[u8]`.
    ///
    /// The returned bytes may embed pointers to freshly allocated, unrooted heap
    /// objects, so they must be written into a frame slot before any further
    /// heap allocation.
    fn bcs_deserialize_value(
        &self,
        ty: InternedType,
        bytes: &[u8],
    ) -> VMResult<Option<MemoryRegion>>;

    /// The constant BCS-serialized size of any value of type `ty`.
    /// Returns `None` if the size is data-dependent (e.g. vectors) or `ty`
    /// reaches `signer`.
    fn constant_serialized_size(&self, ty: InternedType) -> VMResult<Option<u64>>;

    /// Compares the values of type `ty` at `a` and `b` (the natural ordering).
    ///
    /// # Safety
    ///
    /// `a` and `b` must point to valid values of type `ty` that stay
    /// live for the duration of the call.
    unsafe fn compare(&self, a: *const u8, b: *const u8, ty: InternedType) -> VMResult<Ordering>;

    /// Renders the value of type `ty` at `base` as text.
    ///
    /// Never allocates on the VM heap, so callers may hold pointers into it
    /// across the call.
    ///
    /// # Safety
    ///
    /// `base` must point to a fully initialized value of type `ty` that stays
    /// live for the duration of the call.
    unsafe fn format_value(
        &self,
        base: *const u8,
        ty: InternedType,
        options: &FormatOptions,
    ) -> VMResult<String>;

    /// Byte offset of field `i` of the struct `ty`, or `None` when `ty` is not
    /// a struct with that many fields.
    fn field_offset(&self, ty: InternedType, i: usize) -> VMResult<Option<u32>>;

    /// Builds an enum value with variant `tag` and payload `value`, tagged with
    /// `descriptor` for GC tracing, and returns an owned handle. Pass `()` for a
    /// fieldless variant.
    ///
    /// # Safety
    ///
    /// `descriptor` must correctly trace the payload's heap pointers (use the
    /// trivial descriptor for a pointer-free payload), and `tag`/`value` must
    /// form a valid representation of the enum variant.
    unsafe fn new_enum<'a, V: VMValue<'a>>(
        &'a self,
        descriptor: DescriptorId,
        tag: u64,
        value: V,
    ) -> VMResult<Boxed<'a, Opaque>>;

    /// Whether a resource of type `ty` exists at `address` in global storage.
    ///
    /// `ty` must satisfy [`is_resource_type`](crate::types::is_resource_type):
    /// resolving the resource group of anything else is an invariant violation.
    //
    // TODO(cleanup): see if the specializer can lower the caller (object::exists_at) to
    // the `Exists` micro-op directly, dropping this native path.
    fn resource_exists(&self, address: AccountAddress, ty: InternedType) -> VMResult<bool>;

    /// Borrows the resource of type `ty` at `address`, returning a reference to
    /// it. Returns `None` if the resource does not exist.
    ///
    /// `ty` must satisfy [`is_resource_type`](crate::types::is_resource_type):
    /// resolving the resource group of anything else is an invariant violation.
    fn resource_borrow(
        &self,
        address: AccountAddress,
        ty: InternedType,
        mutable: bool,
    ) -> VMResult<Option<Ref<'_, Opaque>>>;

    /// BCS-serializes the by-value argument `i` of type `ty` (e.g. a table key).
    fn bcs_serialize_arg(&self, i: usize, ty: InternedType) -> VMResult<Vec<u8>>;

    /// The `i`-th GC descriptor the native requires.
    fn required_descriptor(&self, i: usize) -> Option<DescriptorId>;

    /// Type of the native's `i`-th return value.
    fn return_type(&self, i: usize) -> VMResult<InternedType>;

    /// The GC descriptor published for the enum type `ty`, if any.
    fn enum_descriptor(&self, ty: InternedType) -> Option<DescriptorId>;

    /// Resolves `address::module_name::func_name`, returning a function value
    /// that can be called back into. The returned value is guaranteed to have
    /// the expected type. If the type turns out to be different, resolution
    /// fails.
    fn resolve_function<'a>(
        &'a self,
        address: AccountAddress,
        module_name: &IdentStr,
        func_name: &IdentStr,
        expected_ty: InternedType,
    ) -> VMResult<Result<Boxed<'a, Opaque>, FunctionResolutionError>>;

    /// Boxes the by-value argument `value_arg` into a fresh heap object built
    /// from `descriptor`, returning an owned handle that stays live for the
    /// rest of the call.
    fn box_arg<'a>(
        &'a self,
        value_arg: usize,
        descriptor: DescriptorId,
    ) -> VMResult<Boxed<'a, Opaque>>;

    // The table ops below take `value_ty`, the entry's stored type, so a
    // working-map miss can resolve its layout and deserialize from storage.

    /// Whether a table entry exists at `(handle, key)`.
    fn table_contains(
        &self,
        handle: TableHandle,
        key: &[u8],
        value_ty: InternedType,
    ) -> VMResult<bool>;

    /// Borrows the table entry at `(handle, key)`, returning a reference to it.
    /// Returns `None` if the entry does not exist.
    fn table_borrow(
        &self,
        handle: TableHandle,
        key: &[u8],
        mutable: bool,
        value_ty: InternedType,
    ) -> VMResult<Option<Ref<'_, Opaque>>>;

    /// Adds an already-boxed `value` to the table referenced by `handle` under
    /// `key`. Returns false if an entry already exists at `key`.
    fn table_add(
        &self,
        handle: TableHandle,
        key: &[u8],
        value: Boxed<'_, Opaque>,
        value_ty: InternedType,
    ) -> VMResult<bool>;

    /// Removes the table entry at `(handle, key)`, returning its value as an
    /// boxed object. Returns `None` if the entry does not exist.
    fn table_remove(
        &self,
        handle: TableHandle,
        key: &[u8],
        value_ty: InternedType,
    ) -> VMResult<Option<Boxed<'_, Opaque>>>;

    /// Obtains a mutable reference to the extension of type `T`.
    ///
    /// Errors if `T` is not installed, or if it is already borrowed.
    fn get_extension<T: NativeExtension>(&self) -> VMResult<RefMut<'_, T>>;

    /// Whether the VM runs in debug mode, as defined by the runtime's
    /// `InterpreterOptions::enable_debugging`.
    fn debugging_enabled(&self) -> bool;

    /// Renders the callers of the function calling this native, outermost
    /// first, each at its call instruction. Errors outside debug mode.
    fn debug_stack_trace(&self) -> VMResult<String>;
}
