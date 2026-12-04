// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Context for lowering stackless exec IR to micro-ops.
//!
//! Builds frame layout information (slot offsets/sizes) needed by the lowerer.
//! All lookups are O(1) via indexed Vecs — no maps.

use super::{frame_too_large, LoweringError};
use crate::{
    lower::{
        gc_layout::{derive_frame_layout, shifted_field_pointer_offsets, type_pointer_offsets},
        translate::{lower_function, LoweredFunction},
    },
    stackless_exec_ir::{
        instr_utils::{
            chain_field_path, field_layout_nominal_in_instr, resource_type_in_instr, NominalKind,
        },
        FunctionIR, Instr, ModuleIR,
    },
};
use mono_move_core::{
    interner::{InternedFunctionRef, InternedIdentifier, InternedModuleId, TypeSubstitutionError},
    native::{NativeIdx, NativeResolver},
    next_captured_value_offset,
    types::{
        is_closed_type, strip_ref, view_type, view_type_list, InternedType, InternedTypeList, Type,
        EMPTY_TYPE_LIST,
    },
    value_layout::REF_LAYOUT_ID,
    Code, DescriptorId, FieldDecl, FieldValueLayout, FrameLayoutInfo, FrameOffset,
    FrameworkSymbols, Function, Interner, LayoutCursor, LayoutFlags, LayoutId, LayoutLimitError,
    LayoutProvider, NoLayout, NominalFields, PreparedModule, SizedSlot, SortedSafePointEntries,
    TooLarge, VMInternalError, VMResult, ValueLayout, VariantValueLayout, ENUM_DATA_OFFSET,
    FRAME_METADATA_SIZE, MAX_ALIGN,
};
use move_binary_format::{
    access::ModuleAccess,
    file_format::{FunctionHandleIndex, VariantFieldHandleIndex},
};
use move_core_types::{account_address::AccountAddress, function::ClosureMask, ident_str};
use shared_dsa::{UnorderedMap, UnorderedSet};

/// Alignment the frame's data region (params + locals + scratch) is rounded to.
const FRAME_ALIGN: u32 = MAX_ALIGN as u32;

/// Appends a scratch slot aligned to [`FRAME_ALIGN`] and returns its frame offset.
/// Returns `FrameTooLarge` if alignment or placement takes the end past `u32::MAX`.
fn reserve_slot(frame: &mut LayoutCursor, size: u32) -> VMResult<FrameOffset> {
    let offset = frame.place(size, FRAME_ALIGN).map_err(frame_too_large)?;
    Ok(FrameOffset(offset))
}

/// Skip reason when lowering needs a size or layout that discovery could not resolve.
const NOT_ALL_TYPES_CONCRETE: &str = "not all types are concrete";

/// Classifies a missing descriptor or derived layout. Only a type recorded as
/// too large ([`NoLayout::TooLarge`]) identifies a size limit.
pub(crate) fn missing_layout_reason(layouts: &dyn LayoutProvider, ty: InternedType) -> NoLayout {
    match layouts.layout_id(ty) {
        Ok(_) => NoLayout::NotPublished,
        Err(no_layout) => no_layout,
    }
}

/// Returns the slot size in bytes. An oversized layout yields the type limit
/// error when the slot needs that layout. An unavailable slot size is an
/// invariant violation labeled with `label`.
pub fn concrete_type_size(
    layouts: &dyn LayoutProvider,
    ty: InternedType,
    label: &'static str,
) -> VMResult<u32> {
    layouts
        .size_and_align(ty)
        .map(|(size, _)| size)
        .map_err(|no_layout| no_layout.into_error(LoweringError::NoConcreteSize { label }))
}

/// Returns the pointee's slot size via [`concrete_type_size`]. A non-reference
/// `ref_ty` is an invariant violation.
pub fn ref_pointee_size(layouts: &dyn LayoutProvider, ref_ty: InternedType) -> VMResult<u32> {
    let pointee = strip_ref(ref_ty).ok_or(LoweringError::ExpectedReferenceType)?;
    concrete_type_size(layouts, pointee, "ref pointee type")
}

/// A frame slot paired with the type of its value.
#[derive(Clone, Copy)]
pub struct TypedSlot {
    pub slot: SizedSlot,
    pub ty: InternedType,
}

/// Pre-computed layout for one call instruction. Arg and ret slots are
/// caller-frame addresses laid out from `callee_base`.
pub struct CallSiteInfo {
    pub callee_module_id: InternedModuleId,
    pub callee_func_name: InternedIdentifier,
    pub arg_slots: Vec<TypedSlot>,
    pub ret_slots: Vec<TypedSlot>,
    /// Empty for non-generic calls.
    pub ty_args: InternedTypeList,
    /// `Some(idx)` when the callee resolves to a registered native.
    pub native_idx: Option<NativeIdx>,
    /// GC descriptors the native requires (for heap allocation etc.)
    pub required_descriptors: Vec<DescriptorId>,
}

/// The types a native needs a published layout and descriptor for, so it can
/// build or deserialize a value of that type at runtime — a global-storage
/// resource in most cases, just as for the resource micro-ops.
///
/// These are conceptually the native's own types -- fetching them from the
/// callee's arguments is merely a convenience.
//
// TODO(completeness): Instead of hard-coding them here, figure out a way to allow natives to declare them.
fn resource_types_for_native(
    interner: &impl Interner,
    module_id: InternedModuleId,
    func_name: InternedIdentifier,
    arg_types: &[InternedType],
    callee_ty_args: &[InternedType],
) -> Vec<InternedType> {
    // TODO(perf): these interner lookups do a map probe (and may allocate) on
    // every call, even though the set of natives is static and finite. Cache the
    // interned module ids / identifiers once.
    let table = interner.module_id_of(&AccountAddress::ONE, ident_str!("table"));
    let object = interner.module_id_of(&AccountAddress::ONE, ident_str!("object"));
    let event = interner.module_id_of(&AccountAddress::ONE, ident_str!("event"));
    let storage_slot = interner.module_id_of(&AccountAddress::ONE, ident_str!("storage_slot"));

    if module_id == object && func_name == interner.identifier_of(ident_str!("exists_at")) {
        return callee_ty_args.first().copied().into_iter().collect();
    }

    // The test-only event queries return `vector<T>`, which they allocate
    // themselves.
    if module_id == event
        && (func_name == interner.identifier_of(ident_str!("emitted_events"))
            || func_name == interner.identifier_of(ident_str!("emitted_events_by_handle")))
    {
        return callee_ty_args
            .first()
            .map(|elem| interner.vector_of(*elem))
            .into_iter()
            .collect();
    }

    if module_id == table {
        let value_ty = if func_name == interner.identifier_of(ident_str!("add_box")) {
            arg_types.get(2).copied()
        } else if func_name == interner.identifier_of(ident_str!("borrow_box"))
            || func_name == interner.identifier_of(ident_str!("borrow_box_mut"))
            || func_name == interner.identifier_of(ident_str!("contains_box"))
            || func_name == interner.identifier_of(ident_str!("remove_box"))
        {
            callee_ty_args.get(2).copied()
        } else {
            None
        };
        return value_ty.into_iter().collect();
    }

    if module_id == storage_slot
        && (func_name == interner.identifier_of(ident_str!("borrow_storage_slot_resource"))
            || func_name == interner.identifier_of(ident_str!("borrow_storage_slot_resource_mut")))
    {
        return callee_ty_args.get(1).copied().into_iter().collect();
    }

    Vec::new()
}

/// Returns type arguments for which the native function should know the layout.
/// For example, `bcs::constant_serialized_size<T>` needs to know layout of `T`.
//
// TODO(completeness): Instead of hard-coding them here, figure out a way to allow natives to declare them.
fn layout_type_args_for_native(
    interner: &impl Interner,
    module_id: InternedModuleId,
    func_name: InternedIdentifier,
    callee_ty_args: &[InternedType],
) -> Vec<InternedType> {
    let bcs = interner.module_id_of(&AccountAddress::ONE, ident_str!("bcs"));
    if module_id == bcs
        && func_name == interner.identifier_of(ident_str!("constant_serialized_size"))
    {
        return callee_ty_args.to_vec();
    }

    Vec::new()
}

/// Returns the type of the event payload retained for output serialization.
//
// TODO(completeness): Let natives declare which payload types need a layout for serialization.
fn serialized_type_arg_for_native(
    interner: &impl Interner,
    module_id: InternedModuleId,
    func_name: InternedIdentifier,
    callee_ty_args: &[InternedType],
) -> Option<InternedType> {
    let ty = callee_ty_args.first().copied()?;
    let event = interner.module_id_of(&AccountAddress::ONE, ident_str!("event"));
    let keeps_value = module_id == event
        && (func_name == interner.identifier_of(ident_str!("write_to_event_store"))
            || func_name == interner.identifier_of(ident_str!("write_module_event_to_store")));
    keeps_value.then_some(ty)
}

/// Publishes and records a GC descriptor for `ty` if its slot size is known.
fn publish_struct_descriptor_for(
    ctx: &impl SpecializerContext,
    ty: InternedType,
    descriptors: &mut UnorderedMap<InternedType, DescriptorId>,
) -> VMResult<()> {
    let size = match ctx.size_and_align(ty) {
        Ok((size, _)) => size,
        Err(NoLayout::TooLarge | NoLayout::NotPublished) => return Ok(()),
    };
    let ptr_offsets = type_pointer_offsets(ctx, ty)?
        .into_iter()
        .map(FrameOffset)
        .collect::<Vec<_>>();
    let id = ctx.publish_struct_descriptor(ty, size, &ptr_offsets);
    descriptors.insert(ty, id);
    Ok(())
}

/// Pre-resolved data for one `PackClosure`, consumed in IR order.
pub struct ClosurePackInfo {
    /// Symbolic target identity, resolved lazily at call time.
    pub func_ref: InternedFunctionRef,
    /// Whether the target is persistent, so the closure can be serialized.
    pub persistent: bool,
    /// GC trace descriptor for the captured-data object; `None` for a
    /// non-capturing closure (no captured-data object is allocated).
    pub captured_data_descriptor_id: Option<DescriptorId>,
    /// Byte width of the captured-data values region (`0` if non-capturing).
    pub values_size: u32,
    /// Layout of the captured values; `None` for a non-capturing closure.
    pub captured_layout_id: Option<LayoutId>,
}

/// Captured-data layout for one capturing `PackClosure`: the GC trace
/// descriptor (the reserved `Trivial` slot when pointer-free), the byte width
/// of the values region, which the allocation needs, and the layout of the
/// captured values, which serialization needs.
#[derive(Clone, Copy)]
pub struct ClosureCapturedInfo {
    pub descriptor_id: DescriptorId,
    pub values_size: u32,
    pub layout_id: LayoutId,
}

/// Per-`PackClosure` outcome of the discovery pass, in IR order.
#[derive(Clone, Copy)]
pub struct DiscoveredClosurePack {
    pub captured: CapturedDataLayout,
    /// Whether the target is persistent, so the closure can be serialized.
    pub persistent: bool,
}

/// Result of discovering the captured-data layout for one `PackClosure`.
#[derive(Clone, Copy)]
pub enum CapturedDataLayout {
    /// Closure captures nothing; no captured-data object is allocated.
    NonCapturing,
    /// Concrete capturing closure with its resolved captured-data layout.
    Capturing(ClosureCapturedInfo),
    /// A capture's layout is unresolved during discovery, for example in a generic
    /// function. Lowering a fully instantiated function requires a resolved record.
    NotDerivable,
    /// A capture has an oversized layout, or the combined capture region exceeds
    /// `u32::MAX`. Discovery publishes no layout or descriptor for the capture region.
    TooLarge,
}

/// One variant field's location within the enum data region. Offset is
/// data-region-relative (0-based after the tag).
#[derive(Copy, Clone)]
pub struct VariantFieldLayout {
    pub offset: u32,
    pub size: u32,
    pub ty: InternedType,
    pub name: InternedIdentifier,
}

/// Lowering layout for one concrete enum type: its published descriptor and,
/// per variant, the field layout within the data region.
pub struct EnumLayout {
    pub descriptor_id: DescriptorId,
    pub variants: Vec<Vec<VariantFieldLayout>>,
}

/// Resolved plan for a variant-field access. Move semantics require the
/// access to abort unless the runtime variant is one the handle names;
/// variants are byte-packed, so the field's byte offset can differ per
/// variant and must be selected by the runtime tag.
pub(crate) struct VariantFieldAccess {
    /// Field byte size, uniform across the handle's variants (same field type).
    pub field_size: u32,
    /// Data-region-relative field offset per variant tag; `None` where that
    /// variant does not declare the field (accessing it must abort). Indexed by
    /// variant tag; length is the enum's variant count.
    pub offsets: Vec<Option<u32>>,
    /// `Some(off)` when every variant declares the field at the same offset:
    /// the static fast path (no tag dispatch or membership check).
    pub uniform_offset: Option<u32>,
}

/// Resolve a `VariantFieldHandleIndex` against the owning enum's derived
/// layout. `enum_ty` is the instantiated owner carried by the instruction. Move
/// groups variants in a handle by field index, not byte layout, so a shared
/// field can sit at different byte offsets across the handle's variants; the
/// access selects the offset by the runtime tag (and aborts for variants that
/// lack the field).
pub(crate) fn resolve_variant_field_access(
    module: &PreparedModule,
    enum_layouts: &UnorderedMap<InternedType, EnumLayout>,
    enum_ty: InternedType,
    vfh: VariantFieldHandleIndex,
) -> VMResult<VariantFieldAccess> {
    let handle = module.variant_field_handle_at(vfh);
    let field_pos = handle.field as usize;
    let layout = enum_layouts
        .get(&enum_ty)
        .ok_or(LoweringError::EnumLayoutNotDerived {
            op: "variant field",
        })?;
    let mut offsets = vec![None; layout.variants.len()];
    let mut field_size = None;
    for &variant in &handle.variants {
        let field = layout
            .variants
            .get(variant as usize)
            .and_then(|fields| fields.get(field_pos))
            .ok_or(LoweringError::VariantFieldIndexOutOfRange)?;
        offsets[variant as usize] = Some(field.offset);
        // The field type is identical across the handle's variants
        // (verifier-enforced), so its size is uniform.
        field_size = Some(field.size);
    }
    let field_size = field_size.ok_or(LoweringError::VariantFieldHandleNoVariants)?;
    // Fast path: field present in every variant at the same offset -> no runtime
    // tag dispatch or membership check needed. A `None` hole (a variant that
    // lacks the field) correctly rejects the fast path.
    let uniform_offset = offsets.first().copied().flatten().filter(|&first| {
        offsets
            .iter()
            .all(|maybe_offset| *maybe_offset == Some(first))
    });
    Ok(VariantFieldAccess {
        field_size,
        offsets,
        uniform_offset,
    })
}

/// Descriptors discovered for a function's type/closure set, threaded from the
/// discovery pass into lowering.
#[derive(Default)]
pub struct LoweringDescriptors {
    /// Concrete `vector<T>` -> the descriptor published for its element.
    pub vectors: UnorderedMap<InternedType, DescriptorId>,
    /// Concrete resource or box type -> its struct descriptor.
    pub structs: UnorderedMap<InternedType, DescriptorId>,
    /// Concrete enum type -> its descriptor + per-variant field layout.
    pub enum_layouts: UnorderedMap<InternedType, EnumLayout>,
    /// Discovery outcome per `PackClosure`, in IR order; consumed positionally
    /// by the build pass.
    pub closure_packs: Vec<DiscoveredClosurePack>,
}

/// Frame layout for one function.
/// TODO(cleanup): a few raw-`u32` fields remain (sizes/alignments); migrate
/// them to dedicated newtypes for consistency with `FrameOffset`.
pub struct LoweringContext<'a> {
    /// Module the function lives in; gives lowering access to the
    /// constant pool and other module-level metadata.
    pub module: &'a PreparedModule,
    /// Type arguments the function is lowered at (empty when non-generic).
    pub ty_args: InternedTypeList,
    /// Home-slot types with `ty_args` substituted, indexed by Home slot id.
    /// The single source of slot types for lowering.
    pub home_types: InternedTypeList,
    /// Interner used to substitute `ty_args` into instruction-embedded types.
    pub interner: &'a dyn Interner,
    /// Published value layouts. Lowering reads struct field offsets/sizes and
    /// GC pointer offsets from here.
    pub layouts: &'a dyn LayoutProvider,
    pub home_slots: Vec<SizedSlot>,
    /// Offset of frame metadata, after the overlapping home and return slots and
    /// any resource-box or enum-pointer scratch slots.
    pub frame_data_size: u32,
    /// Offset just past the frame metadata where callee argument and return slots begin.
    pub callee_base: u32,
    /// In IR order; indexed by `LoweringState::call_site_cursor`.
    pub call_sites: Vec<CallSiteInfo>,
    /// Where `Instr::Ret` writes before the `Return` micro-op. Laid out
    /// from offset 0 so addresses match the caller's `ret_slots`.
    pub return_slots: Vec<SizedSlot>,
    /// Substituted return types, corresponding to `return_slots`.
    pub return_types: InternedTypeList,
    pub num_transfer_positions: u16,
    /// Base offset for scratch used by `parallel_copy::emit_parallel_copy` to
    /// break `Instr::Ret` copy cycles. It follows all callee argument/return slots,
    /// at or above `frame_data_size + FRAME_METADATA_SIZE`, so it cannot overlap
    /// return sources or destinations. Lowering reserves the maximum bytes used
    /// by any return, including padding, or zero if unused.
    ///
    /// Invariant: no callee is active during a return, and scratch values never
    /// live across an allocating micro-op, so they need no GC tracking.
    pub scratch: FrameOffset,
    /// TODO(cleanup): we should consider unifying the various scratch slots below,
    /// even though they are used for different purposes, only one is ever
    /// live at a time, and they have the same GC invariant.
    /// Frame offset of the 8-byte slot used for lowering of [`Instr::MoveTo`]
    /// and [`Instr::MoveFrom`] ([`None`] if no such instructions are present
    /// in the function). This slot holds the intermediate heap pointer (the
    /// "box pointer"): [`Instr::MoveTo`] allocates the resource object here
    /// before publishing it, and [`Instr::MoveFrom`] receives the moved-out
    /// pointer here before unboxing it.
    ///
    /// **Invariant:** this pointer is never a GC root. Its live range never
    /// spans a collection — the allocating instructions that writes it (for
    /// example [`mono_move_core::MicroOp::HeapNew`] for [`Instr::MoveTo`] and
    /// deep copy for [`Instr::MoveFrom`]) collects *before* the write, so it
    /// does not need GC tracking.
    pub resource_box_slot: Option<FrameOffset>,
    /// 8-byte scratch heap-pointer slot for enum `PackVariant`/`UnpackVariant`
    /// when the slot-allocator aliases the enum-pointer slot with a field slot.
    /// `PackVariant` stages the freshly allocated pointer here and publishes it
    /// to `dst` only after the field stores; `UnpackVariant` copies the pointer
    /// here and loads every field from it. Both keep the slot allocator's
    /// read-before-write contract intact. `None` when the function packs/unpacks
    /// no enums.
    ///
    /// Invariant: like `scratch`, its live range never spans an allocating
    /// micro-op (`EnumNew` is the only allocator and writes the pointer here
    /// after allocating), so it needs no GC tracking.
    pub enum_ptr_scratch: Option<FrameOffset>,
    /// GC descriptors for vector types whose element slots can be laid out.
    /// Operations that need a descriptor check for an entry during lowering.
    pub vec_descriptors: UnorderedMap<InternedType, DescriptorId>,
    /// GC descriptors for resource or box types with a known slot layout.
    /// A resource read can report absence without a descriptor.
    pub struct_descriptors: UnorderedMap<InternedType, DescriptorId>,
    /// Concrete enum type -> its descriptor + per-variant field layout.
    ///
    /// Invariant: contains an entry for every enum type whose concrete
    /// variant ops this function lowers (enforced in `try_build_context`).
    pub enum_layouts: UnorderedMap<InternedType, EnumLayout>,
    /// Per-`PackClosure` resolved data, in IR order.
    pub closure_pack_sites: Vec<ClosurePackInfo>,
    /// Per-`CallClosure` return-slot layout (caller-frame addresses laid out
    /// from `callee_base`).
    pub closure_call_sites: Vec<Vec<TypedSlot>>,
}

impl LoweringContext<'_> {
    /// Descriptor published for the elements of the concrete vector type
    /// `vec_ty`, or `None` if no entry exists.
    pub fn vec_descriptor_id(&self, vec_ty: InternedType) -> Option<DescriptorId> {
        self.vec_descriptors.get(&vec_ty).copied()
    }

    /// Struct descriptor published for the concrete resource or box type
    /// `struct_ty`, or `None` if no entry exists.
    pub fn struct_descriptor_id(&self, struct_ty: InternedType) -> Option<DescriptorId> {
        self.struct_descriptors.get(&struct_ty).copied()
    }

    /// Layout published for the concrete enum type `enum_ty`, or `None` if
    /// no entry exists.
    pub fn enum_layout(&self, enum_ty: InternedType) -> Option<&EnumLayout> {
        self.enum_layouts.get(&enum_ty)
    }
}

/// Outcome of attempting to build a [`LoweringContext`]: either the
/// context was built, or the function is intentionally skipped with a
/// human-readable reason for display in the snapshot baseline.
///
/// Layout limit errors and invariant violations propagate through `Err`.
pub enum BuildContextOutcome<'a> {
    Built(LoweringContext<'a>),
    Skipped(&'static str),
}

/// Outcome of attempting to lower a function: either a fully lowered
/// [`Function`] was produced, or lowering was skipped for an
/// unsupported case. As with [`BuildContextOutcome`], layout limits and
/// invariant violations propagate through `Err`.
pub enum LoweringOutcome {
    Built(Function),
    Skipped(&'static str),
}

/// Interned `(module_id, func_name)` identity of a function handle.
fn callee_identity(
    module: &PreparedModule,
    handle_idx: FunctionHandleIndex,
) -> (InternedModuleId, InternedIdentifier) {
    let handle = module.function_handle_at(handle_idx);
    (
        module.module_id_at(handle.module),
        module.interned_identifier_at(handle.name),
    )
}

/// Callee `(params, returns)` from its handle signature, substituted under
/// `ty_args`. The substitution is a no-op when `ty_args` is empty.
fn instantiate_callee_signature(
    module: &PreparedModule,
    interner: &impl Interner,
    handle_idx: FunctionHandleIndex,
    ty_args: InternedTypeList,
) -> VMResult<(InternedTypeList, InternedTypeList)> {
    let sig = module.function_signature_at(handle_idx);
    Ok((
        interner.subst_type_list(sig.params, ty_args)?,
        interner.subst_type_list(sig.returns, ty_args)?,
    ))
}

/// Try to build a [`LoweringContext`] for a monomorphic function.
///
/// Returns:
///
/// - `Ok(Built(ctx))` on success.
/// - `Ok(Skipped(reason))` when lowering must defer or skip the function.
///   The reason appears in the snapshot baseline.
/// - [`LayoutLimitError::FrameTooLarge`] if the frame exceeds `u32::MAX`.
/// - [`LayoutLimitError::TypeTooLarge`] if a required type or captured-data layout
///   exceeds the `u32` limit.
/// - Internal errors if lowering encounters inconsistent input or metadata.
pub fn try_build_context<'a>(
    module_ir: &'a ModuleIR,
    func_ir: &FunctionIR,
    ty_args: InternedTypeList,
    interner: &'a impl Interner,
    layouts: &'a dyn LayoutProvider,
    descriptors: LoweringDescriptors,
    natives: &dyn NativeResolver,
) -> VMResult<BuildContextOutcome<'a>> {
    // 1. Reject `ty_args` whose length doesn't match the declared type
    // parameter count.
    // TODO(correctness): this should not be reachable from valid execution, but the current
    // snapshot printing can reach it for publish-time views.
    let declared_ty_params = module_ir
        .module
        .function_handle_at(func_ir.handle_idx)
        .type_parameters
        .len();
    if view_type_list(ty_args).len() != declared_ty_params {
        return Ok(BuildContextOutcome::Skipped(
            "generic function not instantiated",
        ));
    }

    // 2. Compute home slot layout with natural alignment padding.
    //
    // Slots are laid out linearly in declaration order, padding each to
    // its alignment. This can leave gaps between a small slot followed
    // by a higher-aligned one.
    //
    // TODO(perf): consider a smarter packing (e.g. sort by descending
    // alignment, or bin-pack smaller slots into padding holes) to
    // shrink frame size.
    // TODO(perf): Expose a substitution API that takes and returns non-canonicalized
    // slices of `InternedType`. Today `subst_type_list` operates on
    // `InternedTypeList`, so we have to round-trip `func_ir.home_slot_types`
    // through `type_list_of` to intern it just so substitution accepts it.
    // The intermediate list is only used to feed substitution and then
    // immediately viewed back as a slice via `view_type_list`, so the
    // canonicalization step is pure overhead for this caller.
    let home_list = interner.type_list_of(&func_ir.home_slot_types);
    let home_list = interner.subst_type_list(home_list, ty_args)?;
    let mut home_cursor = LayoutCursor::new();
    let Some(home_slots) = layout_slots(layouts, &mut home_cursor, view_type_list(home_list))?
    else {
        return Ok(BuildContextOutcome::Skipped(NOT_ALL_TYPES_CONCRETE));
    };
    // `frame_data_size` must be `FRAME_ALIGN`-aligned so that
    // `callee_base = frame_data_size + FRAME_METADATA_SIZE` is also
    // aligned (the runtime writes saved pc/fp/func_id as `u64`s
    // starting at `frame_data_size`).
    let home_end = home_cursor.align_to(FRAME_ALIGN).map_err(frame_too_large)?;

    // 3. Build `return_slots` from this function's own signature.
    let own_ret_list = module_ir
        .module
        .function_signature_at(func_ir.handle_idx)
        .returns;
    let own_ret_list = interner.subst_type_list(own_ret_list, ty_args)?;
    let mut ret_cursor = LayoutCursor::new();
    let Some(return_slots) = layout_slots(layouts, &mut ret_cursor, view_type_list(own_ret_list))?
    else {
        return Ok(BuildContextOutcome::Skipped(NOT_ALL_TYPES_CONCRETE));
    };

    // Home and return slots share storage starting at offset zero. The larger
    // aligned end keeps both regions clear of the frame metadata.
    let ret_end = ret_cursor.align_to(FRAME_ALIGN).map_err(frame_too_large)?;
    let mut frame = LayoutCursor::starting_at(home_end.max(ret_end));

    // 4. Verify that each resource op targets a struct in this module, as the
    //    runtime reentrancy check requires. Resource ops take local struct
    //    indices, so this is unreachable for well-formed bytecode: it is defense
    //    in depth against specializer bugs. Substitution cannot change module
    //    membership, so check the original type. Also reserve an 8-byte slot
    //    for the intermediate box pointer used by `move_to` and `move_from`.
    //    This slot must not be registered as a GC root.
    let mut needs_resource_box_slot = false;
    for instr in func_ir.instrs() {
        let Some(resource_ty) = resource_type_in_instr(instr) else {
            continue;
        };
        let in_this_module = matches!(
            view_type(resource_ty),
            Type::Nominal { module_id, .. } if *module_id == module_ir.module.id()
        );
        if !in_this_module {
            return Err(LoweringError::ResourceTypeForeignModule {
                op: instr.opcode_name(),
            }
            .into());
        }
        needs_resource_box_slot |= matches!(instr, Instr::MoveTo { .. } | Instr::MoveFrom { .. });
    }
    let resource_box_slot = needs_resource_box_slot
        .then(|| reserve_slot(&mut frame, 8))
        .transpose()?;

    // 5. Single IR pass over the function's enum ops: (1) verify each one's enum
    //    layout was derivable during discovery, and (2) detect whether
    //    pack/unpack needs the enum-pointer scratch slot.
    let mut needs_enum_ptr_scratch = false;
    for instr in func_ir.instrs() {
        let Some((enum_ty, NominalKind::Enum)) = field_layout_nominal_in_instr(instr) else {
            continue;
        };
        // Discovery keys `enum_layouts` by the substituted type.
        let enum_ty = interner.subst_type(enum_ty, ty_args)?;
        if !descriptors.enum_layouts.contains_key(&enum_ty) {
            return match missing_layout_reason(layouts, enum_ty) {
                NoLayout::TooLarge => Err(LayoutLimitError::TypeTooLarge.into()),
                NoLayout::NotPublished => {
                    Ok(BuildContextOutcome::Skipped("enum layout not derivable"))
                },
            };
        }
        // Pack/unpack may need an 8-byte scratch to keep the enum pointer out of
        // an aliased field slot (resolved per-instruction in lowering; the exact
        // alias depends on final slot offsets, which aren't known yet here).
        if matches!(
            instr,
            Instr::PackVariant { .. } | Instr::UnpackVariant { .. }
        ) {
            needs_enum_ptr_scratch = true;
        }
    }
    let enum_ptr_scratch = needs_enum_ptr_scratch
        .then(|| reserve_slot(&mut frame, 8))
        .transpose()?;

    // The aligned home and return regions and the 8-byte scratch slots leave
    // `frame_data_size` aligned for the frame metadata.
    let frame_data_size = frame.end();
    frame
        .place(FRAME_METADATA_SIZE as u32, 1)
        .map_err(frame_too_large)?;
    let callee_base = frame.end();
    let callee_slots = |list: InternedTypeList| {
        layout_typed_slots_contiguously(
            layouts,
            &mut LayoutCursor::starting_at(callee_base),
            view_type_list(list),
        )
    };

    // TODO(perf): we need to revisit the complexity and performance of this function
    // after support for generic monomorphization is in place.
    // 6. Lay out every callee-frame region in a single IR-order pass: regular
    //    calls (`Call`) and closures (`PackClosure`/`CallClosure`) are disjoint
    //    instruction kinds writing disjoint outputs, so one walk serves both.
    let mut call_sites = Vec::new();
    let mut closure_pack_sites = Vec::new();
    let mut closure_call_sites: Vec<Vec<TypedSlot>> = Vec::new();
    let mut closure_pack_idx = 0usize;
    for instr in func_ir.instrs() {
        let (handle_idx, param_list, ret_list, call_ty_args) = match instr {
            Instr::Call { data } => {
                let resolved_ty_args = interner.subst_type_list(data.ty_args, ty_args)?;
                let (params, returns) = instantiate_callee_signature(
                    &module_ir.module,
                    interner,
                    data.function_handle,
                    resolved_ty_args,
                )?;
                (data.function_handle, params, returns, resolved_ty_args)
            },
            Instr::PackClosure { data } => {
                let closure_ty_args = interner.subst_type_list(data.ty_args, ty_args)?;
                // Bytecode verifier's instruction consistency check should
                // guarantee the invariant below.
                debug_assert!(
                    !data.ty_args.is_empty()
                        || module_ir
                            .module
                            .function_handle_at(data.function_handle)
                            .type_parameters
                            .is_empty(),
                    "non-generic PackClosure must target a non-generic function"
                );
                let (callee_module_id, callee_func_name) =
                    callee_identity(&module_ir.module, data.function_handle);
                // TODO(completeness): support native closure targets. `CallClosure` resolves
                // via `load_function`, which has no IR for natives, so skip them.
                if natives
                    .resolve(callee_module_id, callee_func_name, closure_ty_args)
                    .is_some()
                {
                    return Ok(BuildContextOutcome::Skipped(
                        "native closure target not yet lowered",
                    ));
                }
                let func_ref =
                    interner.function_ref_of(callee_module_id, callee_func_name, closure_ty_args);
                let DiscoveredClosurePack {
                    captured: layout,
                    persistent,
                } = descriptors.closure_packs[closure_pack_idx];
                closure_pack_idx += 1;
                let (captured_data_descriptor_id, values_size, captured_layout_id) = match layout {
                    CapturedDataLayout::NonCapturing => (None, 0, None),
                    CapturedDataLayout::Capturing(info) => (
                        Some(info.descriptor_id),
                        info.values_size,
                        Some(info.layout_id),
                    ),
                    // Instantiated captures must have a published layout record.
                    CapturedDataLayout::NotDerivable => {
                        return Err(LoweringError::CapturedLayoutNotDerivable.into());
                    },
                    // A capture can fit in its home slot and still have no value layout,
                    // as with a vector whose element type is too large.
                    CapturedDataLayout::TooLarge => {
                        return Err(LayoutLimitError::TypeTooLarge.into());
                    },
                };
                closure_pack_sites.push(ClosurePackInfo {
                    func_ref,
                    persistent,
                    captured_data_descriptor_id,
                    values_size,
                    captured_layout_id,
                });
                continue;
            },
            Instr::CallClosure { data } => {
                let Type::Function { results, .. } = view_type(data.closure_ty) else {
                    return Err(VMInternalError::new(
                        LoweringError::ClosureSignatureNotFunction,
                    ));
                };
                let ret_list = interner.subst_type_list(*results, ty_args)?;
                let Some(ret_slots) = callee_slots(ret_list)? else {
                    return Ok(BuildContextOutcome::Skipped(NOT_ALL_TYPES_CONCRETE));
                };
                closure_call_sites.push(ret_slots);
                continue;
            },
            _ => continue,
        };

        let Some(arg_slots) = callee_slots(param_list)? else {
            return Ok(BuildContextOutcome::Skipped(NOT_ALL_TYPES_CONCRETE));
        };
        let Some(ret_slots) = callee_slots(ret_list)? else {
            return Ok(BuildContextOutcome::Skipped(NOT_ALL_TYPES_CONCRETE));
        };
        let (callee_module_id, callee_func_name) = callee_identity(&module_ir.module, handle_idx);
        // TODO(correctness): choose `CallNative` from the callee definition's
        // `is_native` flag instead of qualified-name lookup, which can replace a
        // Move body with a native. The loader rejects such modules on load, but a
        // cross-module `CallNative` skips that load, and the rejection also refuses
        // native-to-Move upgrades that V1 accepts. Once fixed, drop
        // `check_natives_do_not_shadow`. Checking the definition changes which
        // modules are loaded and their gas charges.
        let native_idx = natives.resolve(callee_module_id, callee_func_name, call_ty_args);
        // Check the event payload layout before execution can retain the value
        // for output serialization.
        if native_idx.is_some() {
            if let Some(ty) = serialized_type_arg_for_native(
                interner,
                callee_module_id,
                callee_func_name,
                view_type_list(call_ty_args),
            ) {
                match layouts.layout_id(ty) {
                    Ok(_) => {},
                    Err(NoLayout::NotPublished) => {
                        return Ok(BuildContextOutcome::Skipped(NOT_ALL_TYPES_CONCRETE));
                    },
                    Err(NoLayout::TooLarge) => return Err(LayoutLimitError::TypeTooLarge.into()),
                }
            }
        }
        // Descriptor IDs for the native's resource types (published by the
        // discovery pass, keyed on the concrete type); e.g. `add_box` uses its
        // entry to box the inserted value.
        let required_descriptors = resource_types_for_native(
            interner,
            callee_module_id,
            callee_func_name,
            view_type_list(param_list),
            view_type_list(call_ty_args),
        )
        .iter()
        .filter_map(|ty| {
            if matches!(view_type(*ty), Type::Vector { .. }) {
                descriptors.vectors.get(ty).copied()
            } else {
                descriptors.structs.get(ty).copied()
            }
        })
        .collect::<Vec<_>>();
        call_sites.push(CallSiteInfo {
            callee_module_id,
            callee_func_name,
            arg_slots,
            ret_slots,
            ty_args: call_ty_args,
            native_idx,
            required_descriptors,
        });
    }

    // Each `PackClosure` consumes one layout in order, so the cursor must reach
    // the end of the discovered set.
    debug_assert_eq!(
        closure_pack_idx,
        descriptors.closure_packs.len(),
        "PackClosure count diverged from discovered closure packs"
    );

    // 7. Place `Ret` scratch after the callee argument/return region, beyond
    //    both Transfer sources and frame data that remains live across calls.
    let scratch = call_sites
        .iter()
        .flat_map(|cs| cs.arg_slots.iter().chain(cs.ret_slots.iter()))
        // Closure calls reserve only a caller-frame return region (the runtime
        // stages args into the callee frame); include it so reads stay in bounds.
        .chain(closure_call_sites.iter().flatten())
        .map(|ts| ts.slot.offset.0 + ts.slot.size)
        .max()
        // Leaf function: no callee slots needed beyond metadata.
        .unwrap_or(callee_base);
    let scratch = FrameOffset(scratch);

    Ok(BuildContextOutcome::Built(LoweringContext {
        module: &module_ir.module,
        ty_args,
        home_types: home_list,
        interner,
        layouts,
        home_slots,
        frame_data_size,
        callee_base,
        call_sites,
        return_slots,
        return_types: own_ret_list,
        num_transfer_positions: func_ir.num_transfer_positions,
        scratch,
        resource_box_slot,
        enum_ptr_scratch,
        vec_descriptors: descriptors.vectors,
        struct_descriptors: descriptors.structs,
        enum_layouts: descriptors.enum_layouts,
        closure_pack_sites,
        closure_call_sites,
    }))
}

/// Places naturally aligned slots in order. On failure, the cursor still holds
/// the end of the last successful placement. An unavailable slot size returns
/// `Ok(None)`. An oversized slot layout returns `TypeTooLarge`. Overflow during
/// placement returns `FrameTooLarge`.
fn layout_typed_slots_contiguously(
    layouts: &dyn LayoutProvider,
    cursor: &mut LayoutCursor,
    types: &[InternedType],
) -> VMResult<Option<Vec<TypedSlot>>> {
    let mut slots = Vec::with_capacity(types.len());
    for &ty in types {
        let (size, align) = match layouts.size_and_align(ty) {
            Ok(size_and_align) => size_and_align,
            Err(NoLayout::NotPublished) => return Ok(None),
            Err(NoLayout::TooLarge) => return Err(LayoutLimitError::TypeTooLarge.into()),
        };
        let offset = cursor.place(size, align).map_err(frame_too_large)?;
        slots.push(TypedSlot {
            slot: SizedSlot {
                offset: FrameOffset(offset),
                size,
                align,
            },
            ty,
        });
    }
    Ok(Some(slots))
}

/// Discards the type tags from [`layout_typed_slots_contiguously`].
/// Currently the only layout strategy used; callers whose correctness
/// doesn't depend on contiguous layout (e.g., home slots, where a
/// future bin-packer could shrink the frame) could be migrated to a
/// non-contiguous strategy without affecting arg/ret callers.
fn layout_slots(
    layouts: &dyn LayoutProvider,
    cursor: &mut LayoutCursor,
    types: &[InternedType],
) -> VMResult<Option<Vec<SizedSlot>>> {
    Ok(layout_typed_slots_contiguously(layouts, cursor, types)?
        .map(|slots| slots.into_iter().map(|ts| ts.slot).collect()))
}

/// Provides context to specializer so it can obtain external information
/// about types (e.g., their sizes, fields of structs if available) as well
/// as publish new information about types discovered to the context.
pub trait SpecializerContext: LayoutProvider {
    /// Returns fields of a struct or variants with fields of an enum. If
    /// this information is not available in context, returns [`None`].
    fn get_fields(
        &mut self,
        module_id: &InternedModuleId,
        nominal_name: &InternedIdentifier,
    ) -> VMResult<Option<NominalFields>>;

    /// Whether module `module_id` defines `func_name` as a persistent function:
    /// public or `#[persistent]`.
    fn function_is_persistent(
        &mut self,
        module_id: &InternedModuleId,
        func_name: &InternedIdentifier,
    ) -> VMResult<bool>;

    /// Publishes a vector descriptor for `elem_ty` (with byte width
    /// `elem_size` and intra-element heap-pointer offsets
    /// `elem_ptr_offsets`), returning the assigned [`DescriptorId`].
    /// Idempotent on `elem_ty`: subsequent calls with the same element
    /// type return the same id without appending.
    fn publish_vec_descriptor(
        &self,
        elem_ty: InternedType,
        elem_size: u32,
        elem_ptr_offsets: &[FrameOffset],
    ) -> DescriptorId;

    /// Returns the already-published vector-descriptor id for `elem_ty`,
    /// or `None` if no descriptor has been published yet.
    fn vec_descriptor_for(&self, elem_ty: InternedType) -> Option<DescriptorId>;

    /// Publishes an enum descriptor for `enum_ty` (byte width `size` and
    /// per-variant heap-pointer offsets `variant_pointer_offsets`, each
    /// relative to the data region after the 8-byte tag), returning the
    /// assigned [`DescriptorId`]. Idempotent on `enum_ty`.
    fn publish_enum_descriptor(
        &self,
        enum_ty: InternedType,
        size: u32,
        variant_pointer_offsets: Vec<Vec<u32>>,
    ) -> DescriptorId;

    /// GC trace descriptor for a captured-data object with values-region size
    /// `values_size` and intra-values heap-pointer offsets `pointer_offsets`.
    /// Pointer-free captures return `TRIVIAL_DESCRIPTOR_ID`; pointer-bearing
    /// ones reuse-or-create a descriptor keyed on the pointer-offset shape.
    fn publish_captured_data_descriptor(
        &self,
        values_size: u32,
        pointer_offsets: &[FrameOffset],
    ) -> DescriptorId;

    /// Publishes the layout of a closure's captured values, an anonymous struct
    /// with one field per capture, and returns its id. Idempotent on
    /// `captured`, the captured types in capture order.
    //
    // TODO(metering): each distinct list of captured types is a permanent
    // layout in a global cache that nothing bounds or charges.
    fn publish_captured_values_layout(
        &self,
        captured: InternedTypeList,
        layout: ValueLayout,
    ) -> LayoutId;

    /// Publishes a typed layout or reuses its existing ID. Returns `None` for
    /// an anonymous layout or a type already recorded as oversized.
    fn publish_layout(&self, layout: ValueLayout) -> Option<LayoutId>;

    /// Records the closed type `ty` as too large only if it has no record yet.
    /// [`LayoutProvider::layout_id`] then returns [`NoLayout::TooLarge`].
    fn publish_too_large(&self, ty: InternedType);

    /// The framework symbols, interned once per context.
    fn framework_symbols(&self) -> &FrameworkSymbols;

    /// Publishes the variant-body layouts of `enum_ty` (one per variant, in tag
    /// order), returning their ids. Idempotent on `enum_ty`: re-publishing the
    /// same enum reuses the cached ids rather than appending a fresh set.
    /// Variant bodies have no Move type of their own, so they are keyed by the
    /// owning enum.
    fn publish_variant_layouts(
        &self,
        enum_ty: InternedType,
        variants: Vec<ValueLayout>,
    ) -> Box<[LayoutId]>;

    /// Publishes a struct descriptor for `struct_ty` (with payload size `size`
    /// and intra-struct heap-pointer offsets `ptr_offsets`), returning the
    /// assigned [`DescriptorId`]. Used for resources spilled to the heap by
    /// `move_to`. Idempotent on `struct_ty`.
    fn publish_struct_descriptor(
        &self,
        struct_ty: InternedType,
        size: u32,
        ptr_offsets: &[FrameOffset],
    ) -> DescriptorId;
}

/// Interned type list of a closure target's captured parameters (the mask-set
/// subset of its params, in ascending index order), substituted by `ty_args`.
/// Returns `None` for a non-capturing closure (`mask` empty).
///
/// Used by the discovery pass to derive the captured-data layout (values size
/// and heap-pointer offsets).
fn captured_types_of(
    interner: &impl Interner,
    module_ir: &ModuleIR,
    function_handle_idx: FunctionHandleIndex,
    mask: ClosureMask,
    ty_args: InternedTypeList,
) -> VMResult<Option<InternedTypeList>> {
    if mask.captured_count() == 0 {
        return Ok(None);
    }
    let params = module_ir
        .module
        .function_signature_at(function_handle_idx)
        .params;
    let params = interner.subst_type_list(params, ty_args)?;
    let captured: Vec<InternedType> = view_type_list(params)
        .iter()
        .enumerate()
        .filter_map(|(i, &ty)| mask.is_captured(i).then_some(ty))
        .collect();
    Ok(Some(interner.type_list_of(&captured)))
}

/// Attempts to lower a function.
///
/// `descriptors` must come from discovery for `func_ir` and `ty_args`. It
/// contains the available vector and resource descriptors and the discovery
/// outcome for each closure pack.
///
/// Returns:
///
/// - `Ok(LoweringOutcome::Built(f))` on success.
/// - `Ok(LoweringOutcome::Skipped(reason))` when `try_build_context`
///   reports an out-of-scope shape. The caller decides how to handle
///   this: today, the loader surfaces it as a load-time error while
///   keeping any side-effects (side-loaded dependencies, gas charges)
///   that earlier phases already committed to the read-set.
/// - [`LayoutLimitError::FrameTooLarge`] if the frame exceeds `u32::MAX`.
/// - [`LayoutLimitError::TypeTooLarge`] if a required type or captured-data layout
///   exceeds the `u32` limit.
/// - Internal errors if lowering encounters inconsistent input or metadata.
pub fn try_lower_function(
    module_ir: &ModuleIR,
    func_ir: &FunctionIR,
    ty_args: InternedTypeList,
    interner: &impl Interner,
    layouts: &dyn LayoutProvider,
    descriptors: LoweringDescriptors,
    natives: &dyn NativeResolver,
) -> VMResult<LoweringOutcome> {
    let ctx = match try_build_context(
        module_ir,
        func_ir,
        ty_args,
        interner,
        layouts,
        descriptors,
        natives,
    )? {
        BuildContextOutcome::Built(c) => c,
        BuildContextOutcome::Skipped(reason) => return Ok(LoweringOutcome::Skipped(reason)),
    };

    let name = module_ir.module.interned_identifier_at(func_ir.name_idx);
    let LoweredFunction {
        code,
        origins,
        entry_gas,
        mut safe_points,
        scratch_size,
    } = lower_function(func_ir, &ctx)?;
    // TODO(perf): drop this sort if we can guarantee the input is already
    // sorted. `pc_map` is monotone and `emit` pushes in code-offset
    // order, so it's structurally a no-op today — kept as a safety
    // net for now.
    safe_points.sort_by_key(|e| e.code_offset.0);

    // Per-parameter (offset, size, align) and substituted type, in
    // declaration order.
    let param_slots = ctx.home_slots[..func_ir.num_params as usize].to_vec();
    let param_tys = view_type_list(ctx.home_types)[..func_ir.num_params as usize].to_vec();
    let param_and_local_sizes_sum = ctx.frame_data_size as usize;
    let extended_frame_size = ctx.scratch + scratch_size;

    // Derive `frame_layout` and `zero_frame` from the substituted home-slot
    // types — `gc_layout` rejects raw `TypeParam`s.
    let derived = derive_frame_layout(&ctx, func_ir, view_type_list(ctx.home_types))?;

    Ok(LoweringOutcome::Built(Function {
        func_ref: interner.function_ref_of(module_ir.module.id(), name, ty_args),
        def_idx: func_ir.def_idx,
        has_module_lock: module_ir.module.definition_has_module_lock(func_ir.def_idx),
        is_persistent: module_ir.module.definition_is_persistent(func_ir.def_idx),
        code: Code::with_origins(code, origins),
        entry_gas,
        param_slots,
        param_tys,
        return_slots: ctx.return_slots,
        return_tys: ctx.return_types,
        param_region_size: derived.param_region_size as usize,
        param_and_local_sizes_sum,
        extended_frame_size,
        zero_frame: derived.zero_frame,
        frame_layout: FrameLayoutInfo::new(derived.heap_ptr_offsets),
        safe_point_layouts: SortedSafePointEntries::new(safe_points),
    }))
}

/// Discovers lowering metadata for each function in `module_ir`. Publishes
/// type layout records and returns the available descriptors, enum field
/// layouts, and captured-data outcomes.
///
/// Open types and types from unloaded modules may remain unresolved. Discovery
/// records a type known to exceed the layout limit as too large.
pub fn try_discover_types_for_lowering_in_module(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    module_ir: &ModuleIR,
) -> VMResult<LoweringDescriptors> {
    let mut visited = UnorderedSet::new();
    let mut descriptors = LoweringDescriptors::default();
    for func_ir in module_ir.functions.iter().filter_map(|f| f.as_ref()) {
        try_discover_types_for_lowering_in_function_impl(
            ctx,
            interner,
            module_ir,
            func_ir,
            EMPTY_TYPE_LIST,
            &mut visited,
            &mut descriptors,
        )?;
    }
    Ok(descriptors)
}

/// Per-function variant of [`try_discover_types_for_lowering_in_module`]. Returns
/// the descriptor maps discovered for this function's type/closure set.
pub fn try_discover_types_for_lowering_in_function(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    module_ir: &ModuleIR,
    func_ir: &FunctionIR,
    ty_args: InternedTypeList,
) -> VMResult<LoweringDescriptors> {
    let mut visited = UnorderedSet::new();
    let mut descriptors = LoweringDescriptors::default();
    try_discover_types_for_lowering_in_function_impl(
        ctx,
        interner,
        module_ir,
        func_ir,
        ty_args,
        &mut visited,
        &mut descriptors,
    )?;
    Ok(descriptors)
}

/// Publishes metadata for reading resource `ty` outside lowered code. A sized
/// resource gets a layout and a struct descriptor. An oversized resource is
/// only recorded as too large. Returns `false` if `ty` is unresolved.
pub fn publish_resource_type(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    ty: InternedType,
) -> VMResult<bool> {
    let mut visited = UnorderedSet::new();
    let mut descriptors = LoweringDescriptors::default();
    let layout = discover_resource_type(
        ctx,
        interner,
        ty,
        EMPTY_TYPE_LIST,
        &mut visited,
        &mut descriptors,
    )?;
    Ok(!matches!(layout, Discovered::Deferred))
}

/// Discovers the resource's layout record under `ty_args` and publishes its GC
/// descriptor when the slot size is known.
fn discover_resource_type(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    ty: InternedType,
    ty_args: InternedTypeList,
    visited: &mut UnorderedSet<InternedType>,
    descriptors: &mut LoweringDescriptors,
) -> VMResult<Discovered> {
    let layout = discover_type_metadata(ctx, interner, ty, ty_args, visited, descriptors)?;
    let ty = interner.subst_type(ty, ty_args)?;
    publish_struct_descriptor_for(ctx, ty, &mut descriptors.structs)?;
    Ok(layout)
}

fn try_discover_types_for_lowering_in_function_impl(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    module_ir: &ModuleIR,
    func_ir: &FunctionIR,
    ty_args: InternedTypeList,
    visited: &mut UnorderedSet<InternedType>,
    descriptors: &mut LoweringDescriptors,
) -> VMResult<()> {
    for &ty in func_ir.home_slot_types.iter() {
        discover_type_metadata(ctx, interner, ty, ty_args, visited, descriptors)?;
    }
    let own_handle = module_ir.module.function_handle_at(func_ir.handle_idx);
    for &ty in module_ir.module.interned_types_at(own_handle.return_) {
        discover_type_metadata(ctx, interner, ty, ty_args, visited, descriptors)?;
    }
    for instr in func_ir.instrs() {
        // Discover direct-call parameter and return types. Closure arguments
        // are covered by `home_slot_types`; closure results also need a signature
        // walk because they may stay in Transfer slots.
        let (params, returns, handle_idx, callee_ty_args) = match instr {
            Instr::Call { data } => {
                let (params, returns) = instantiate_callee_signature(
                    &module_ir.module,
                    interner,
                    data.function_handle,
                    data.ty_args,
                )?;
                (
                    Some(params),
                    Some(returns),
                    Some(data.function_handle),
                    data.ty_args,
                )
            },
            Instr::CallClosure { data } => {
                let Type::Function { results, .. } = view_type(data.closure_ty) else {
                    return Err(VMInternalError::new(
                        LoweringError::ClosureSignatureNotFunction,
                    ));
                };
                (None, Some(*results), None, EMPTY_TYPE_LIST)
            },
            _ => (None, None, None, EMPTY_TYPE_LIST),
        };
        if let Some(params) = params {
            for &ty in view_type_list(params) {
                discover_type_metadata(ctx, interner, ty, ty_args, visited, descriptors)?;
            }
        }
        if let Some(returns) = returns {
            for &ty in view_type_list(returns) {
                discover_type_metadata(ctx, interner, ty, ty_args, visited, descriptors)?;
            }
        }

        // Natives that read or write global-storage resources need the resource
        // type's layout (to deserialize a working-map miss) and a struct
        // descriptor (so the deserialized value is GC-traceable), exactly like
        // the resource micro-ops below.
        if let Some(handle_idx) = handle_idx {
            let (module_id, func_name) = callee_identity(&module_ir.module, handle_idx);
            let arg_types = view_type_list(params.expect("call instruction has params"));
            for resource_ty in resource_types_for_native(
                interner,
                module_id,
                func_name,
                arg_types,
                view_type_list(callee_ty_args),
            ) {
                discover_resource_type(ctx, interner, resource_ty, ty_args, visited, descriptors)?;
            }

            // Here we only need layout, so there is no need to publish the type descriptor.
            for layout_ty in layout_type_args_for_native(
                interner,
                module_id,
                func_name,
                view_type_list(callee_ty_args),
            ) {
                discover_type_metadata(ctx, interner, layout_ty, ty_args, visited, descriptors)?;
            }
        }

        // Catch the field-layout nominal an instruction references directly
        // that isn't reached by the home/call walks above. For fused chains
        // this is the first owner only: walking it transitively reaches every
        // later owner because each is the previous hop's field type.
        debug_assert!(
            chain_path_is_inline_contained(interner, &module_ir.module, instr),
            "chain path owner is not the previous hop's field type"
        );
        if let Some((ty, _kind)) = field_layout_nominal_in_instr(instr) {
            discover_type_metadata(ctx, interner, ty, ty_args, visited, descriptors)?;
        }

        // `PackClosure`: resolve the captured-data layout and the target's
        // persistence, and record them positionally, in IR order, for the build
        // pass.
        if let Instr::PackClosure { data } = instr {
            let closure_ty_args = interner.subst_type_list(data.ty_args, ty_args)?;
            let captured = discover_captured_data_descriptor(
                ctx,
                interner,
                module_ir,
                data.function_handle,
                data.mask,
                closure_ty_args,
                visited,
                descriptors,
            )?;
            let persistent = match module_ir
                .module
                .function_handle_is_persistent(data.function_handle)
            {
                Some(persistent) => persistent,
                None => {
                    let (module_id, func_name) =
                        callee_identity(&module_ir.module, data.function_handle);
                    ctx.function_is_persistent(&module_id, &func_name)?
                },
            };
            descriptors.closure_packs.push(DiscoveredClosurePack {
                captured,
                persistent,
            });
        }

        // Resources accessed by global-storage ops are laid out as heap
        // objects, so `move_to` can spill the inline value. Discover the
        // resource's layout, then publish a struct descriptor keyed on the
        // concrete resource type.
        if let Some(resource_ty) = resource_type_in_instr(instr) {
            discover_resource_type(ctx, interner, resource_ty, ty_args, visited, descriptors)?;
        }

        // The walks above don't reach a constant's own type. A vector
        // constant needs its (possibly nested) vector descriptors published
        // so `StoreImmVec` can resolve them at runtime, so discover the
        // constant's type here.
        if let Instr::LdConst { const_idx, .. } = instr {
            let ty = module_ir.module.interned_constant_type_at(*const_idx);
            discover_type_metadata(ctx, interner, ty, ty_args, visited, descriptors)?;
        }
    }

    Ok(())
}

/// Field names of a closure's captured values, by position. A mask has 64
/// bits, so a closure captures at most 64 values.
const CAPTURE_FIELD_NAMES: [&str; 64] = [
    "_0", "_1", "_2", "_3", "_4", "_5", "_6", "_7", "_8", "_9", "_10", "_11", "_12", "_13", "_14",
    "_15", "_16", "_17", "_18", "_19", "_20", "_21", "_22", "_23", "_24", "_25", "_26", "_27",
    "_28", "_29", "_30", "_31", "_32", "_33", "_34", "_35", "_36", "_37", "_38", "_39", "_40",
    "_41", "_42", "_43", "_44", "_45", "_46", "_47", "_48", "_49", "_50", "_51", "_52", "_53",
    "_54", "_55", "_56", "_57", "_58", "_59", "_60", "_61", "_62", "_63",
];

/// Resolves the captured-data layout for one `PackClosure`: which of
/// [`CapturedDataLayout`]'s cases it is and, when capturing, its GC trace
/// descriptor, values-region size and the layout of the captured values.
///
/// Captured values are laid out at their natural alignment (see
/// [`next_captured_value_offset`]) so heap pointers inside captures stay
/// 8-aligned for the GC; `values_size` and the descriptor's `pointer_offsets`
/// reflect that padded layout.
///
/// An oversized capture yields [`CapturedDataLayout::TooLarge`] even when
/// another capture's layout remains unresolved.
fn discover_captured_data_descriptor(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    module_ir: &ModuleIR,
    fhi: FunctionHandleIndex,
    mask: ClosureMask,
    ty_args: InternedTypeList,
    visited: &mut UnorderedSet<InternedType>,
    descriptors: &mut LoweringDescriptors,
) -> VMResult<CapturedDataLayout> {
    let Some(captured_list) = captured_types_of(interner, module_ir, fhi, mask, ty_args)? else {
        return Ok(CapturedDataLayout::NonCapturing);
    };
    let captured = view_type_list(captured_list);
    let mut field_ids = Vec::with_capacity(captured.len());
    let mut too_large = false;
    let mut deferred = false;
    for &ty in captured {
        // The capture types are already substituted, so the walk needs no
        // further type arguments. Everything below reads the layout it
        // publishes.
        match discover_type_metadata(ctx, interner, ty, EMPTY_TYPE_LIST, visited, descriptors)? {
            Discovered::Sized(id) => field_ids.push(id),
            Discovered::TooLarge => too_large = true,
            Discovered::Deferred => deferred = true,
        }
    }
    if too_large {
        return Ok(CapturedDataLayout::TooLarge);
    }
    if deferred {
        return Ok(CapturedDataLayout::NotDerivable);
    }

    let mut cursor = 0usize;
    let mut max_align = 1u32;
    let mut fields = Vec::with_capacity(captured.len());
    for (index, (&ty, &id)) in captured.iter().zip(&field_ids).enumerate() {
        let layout = ctx.layout(id).ok_or(LoweringError::LayoutIdUnresolved)?;
        let (size, align) = (layout.size, layout.align);
        let (offset, next) = next_captured_value_offset(cursor, size as usize, align as usize);
        // Captures have no names, so they are named by position.
        let name = CAPTURE_FIELD_NAMES
            .get(index)
            .copied()
            .ok_or(LoweringError::CapturedValuesOverflow)?;
        let Ok(offset) = u32::try_from(offset) else {
            return Ok(CapturedDataLayout::TooLarge);
        };
        fields.push(VariantFieldLayout {
            offset,
            size,
            ty,
            name: InternedIdentifier::from_static(name),
        });
        max_align = max_align.max(align);
        cursor = next;
    }
    let Ok(values_size) = u32::try_from(cursor) else {
        return Ok(CapturedDataLayout::TooLarge);
    };
    let layout =
        try_build_inline_value_layout(&*ctx, None, &fields, &field_ids, values_size, max_align)?;
    let layout_id = ctx.publish_captured_values_layout(captured_list, layout);
    // The GC traces exactly the pointers the captured values' layout holds.
    let pointer_offsets = ctx
        .pointer_offsets(layout_id)
        .ok_or(LoweringError::LayoutIdUnresolved)?
        .into_iter()
        .map(FrameOffset)
        .collect::<Vec<_>>();
    let descriptor_id = ctx.publish_captured_data_descriptor(values_size, &pointer_offsets);
    Ok(CapturedDataLayout::Capturing(ClosureCapturedInfo {
        descriptor_id,
        values_size,
        layout_id,
    }))
}

/// Substitutes each declared field's type by the owning nominal's type
/// arguments, keeping the declared names.
fn subst_field_decls(
    interner: &impl Interner,
    decls: &[FieldDecl],
    ty_args: InternedTypeList,
) -> Result<Vec<FieldDecl>, TypeSubstitutionError> {
    decls
        .iter()
        .map(|decl| {
            Ok(FieldDecl {
                name: decl.name,
                ty: interner.subst_type(decl.ty, ty_args)?,
            })
        })
        .collect()
}

/// Returns the field layouts, padded region size, and maximum field alignment.
/// Fields follow declaration order and the same alignment rules as call
/// arguments and returns. `Pack` and `Unpack` rely on that order to copy
/// forward or backward without overwriting unread fields.
/// An unavailable field slot propagates its [`NoLayout`] error. Overflow in
/// placement or trailing padding returns [`NoLayout::TooLarge`].
fn layout_inline_fields(
    layouts: &dyn LayoutProvider,
    decls: &[FieldDecl],
) -> Result<(Vec<VariantFieldLayout>, u32, u32), NoLayout> {
    let mut cursor = LayoutCursor::new();
    let mut fields = Vec::with_capacity(decls.len());
    for decl in decls {
        let (size, align) = layouts.size_and_align(decl.ty)?;
        let offset = cursor.place(size, align)?;
        fields.push(VariantFieldLayout {
            offset,
            size,
            ty: decl.ty,
            name: decl.name,
        });
    }
    let max_align = cursor.max_align();
    let total = cursor.align_to(max_align)?;
    Ok((fields, total, max_align))
}

/// Builds the inline layout of a struct, an enum variant body, or a closure's
/// captures from the fields and their layout IDs. Only a struct has its own `ty`.
/// `total` and `align` describe the aggregate in memory.
///
/// Each field must have one ID that resolves to its layout.
fn try_build_inline_value_layout(
    ctx: &impl SpecializerContext,
    ty: Option<InternedType>,
    field_layouts: &[VariantFieldLayout],
    field_ids: &[LayoutId],
    total: u32,
    align: u32,
) -> VMResult<ValueLayout> {
    if field_layouts.len() != field_ids.len() {
        return Err(VMInternalError::new(
            LoweringError::FieldLayoutIdCountMismatch {
                fields: field_layouts.len(),
                ids: field_ids.len(),
            },
        ));
    }
    let mut layout_fields = Vec::with_capacity(field_layouts.len());
    let mut fixed_bcs_total: u64 = 0;
    let mut data_dependent = false;
    let mut packed_size: u64 = 0;
    let mut fields_no_pointers_no_padding = true;
    let mut all_bytes_valid = true;
    for (field, &id) in field_layouts.iter().zip(field_ids) {
        let Some(child) = ctx.layout(id) else {
            return Err(VMInternalError::new(LoweringError::LayoutIdUnresolved));
        };
        layout_fields.push(FieldValueLayout {
            offset: field.offset,
            id,
            name: field.name,
        });
        match child.fixed_bcs_size {
            Some(bcs_sz) => fixed_bcs_total = fixed_bcs_total.saturating_add(bcs_sz as u64),
            None => data_dependent = true,
        }
        packed_size = packed_size.saturating_add(child.size as u64);
        fields_no_pointers_no_padding &= child.has_no_pointers_no_padding();
        all_bytes_valid &= child.all_byte_patterns_valid();
    }

    debug_assert!(
        fixed_bcs_total <= u64::from(total),
        "a field's fixed BCS size exceeds its in-memory size"
    );
    let fixed_bcs_size = if data_dependent || fixed_bcs_total > u32::MAX as u64 {
        None
    } else {
        Some(fixed_bcs_total as u32)
    };
    // No pointers and no padding exactly when every field is itself pointer-
    // and padding-free and the fields fill `total` with no alignment gaps. Not
    // derived from `fixed_bcs_size`: `signer` is pointer-free yet `None`.
    let mut flags = LayoutFlags::empty();
    if fields_no_pointers_no_padding && packed_size == total as u64 {
        flags |= LayoutFlags::NO_POINTERS_NO_PADDING;
        // Raw-copy deserialization only when no field reaches a `bool`, which
        // needs per-byte validation that a single `memcpy` would skip.
        if all_bytes_valid {
            flags |= LayoutFlags::ALL_BYTE_PATTERNS_VALID;
        }
    }
    Ok(ValueLayout::struct_layout(
        ty,
        total,
        align,
        fixed_bcs_size,
        flags,
        layout_fields.into_boxed_slice(),
    ))
}

/// Invariant behind first-owner-only chain discovery: each later `path` owner
/// must be the previous hop's field type, so the transitive walk of the first
/// owner reaches every later one. Trivially true for non-chain instructions.
fn chain_path_is_inline_contained<SlotForm>(
    interner: &impl Interner,
    module: &PreparedModule,
    instr: &Instr<SlotForm>,
) -> bool {
    let Some(path) = chain_field_path(instr) else {
        return true;
    };
    path.windows(2).all(|hops| {
        let ((owner, field_handle), (next_owner, _)) = (hops[0], hops[1]);
        let Type::Nominal { ty_args, .. } = view_type(owner) else {
            return false;
        };
        interner
            .subst_type(module.interned_field_type_at(field_handle), *ty_args)
            .is_ok_and(|field_ty| field_ty == next_owner)
    })
}

/// Publishes the layout and struct descriptor of the resources an
/// `0x1::object::Object<T>` is read through: `T` itself and
/// `0x1::object::ObjectCore`. A no-op for every other nominal.
///
/// Neither is reachable from the object's own fields, but checking an object
/// argument reads both from storage.
//
// TODO(completeness): hard-coded here, like `resource_types_for_native`.
fn discover_object_resource_types(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    module_id: InternedModuleId,
    name: InternedIdentifier,
    ty_args: InternedTypeList,
    visited: &mut UnorderedSet<InternedType>,
    descriptors: &mut LoweringDescriptors,
) -> VMResult<()> {
    let &[resource] = view_type_list(ty_args) else {
        return Ok(());
    };
    let symbols = ctx.framework_symbols();
    if module_id != symbols.object || name != symbols.object_struct {
        return Ok(());
    }
    for ty in [resource, symbols.object_core] {
        discover_type_metadata(ctx, interner, ty, EMPTY_TYPE_LIST, visited, descriptors)?;
        publish_struct_descriptor_for(ctx, ty, &mut descriptors.structs)?;
    }
    Ok(())
}

/// What discovery learned about a type's layout.
enum Discovered {
    /// The type's published layout.
    Sized(LayoutId),
    /// The type is recorded as too large.
    TooLarge,
    /// Discovery cannot resolve the layout yet.
    Deferred,
}

impl From<Result<LayoutId, NoLayout>> for Discovered {
    fn from(layout: Result<LayoutId, NoLayout>) -> Self {
        match layout {
            Ok(id) => Discovered::Sized(id),
            Err(NoLayout::TooLarge) => Discovered::TooLarge,
            Err(NoLayout::NotPublished) => Discovered::Deferred,
        }
    }
}

/// Discovers child types before publishing the type's layout record. Returns
/// [`Discovered::TooLarge`] for an oversized layout and [`Discovered::Deferred`]
/// if discovery cannot resolve the layout yet.
///
/// For vectors, records the GC descriptor in `descriptors` when the element's
/// slot size and pointer offsets are available.
///
/// TODO(correctness): For fields, we need to check borrow instructions to make sure the
///       offsets are calculated for them.
/// TODO(metering): Make this not recursive.
fn discover_type_metadata(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    ty: InternedType,
    ty_args: InternedTypeList,
    visited: &mut UnorderedSet<InternedType>,
    descriptors: &mut LoweringDescriptors,
) -> VMResult<Discovered> {
    let ty = interner.subst_type(ty, ty_args)?;
    if !visited.insert(ty) {
        return Ok(ctx.layout_id(ty).into());
    }

    match view_type(ty) {
        Type::Bool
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
        | Type::I256
        | Type::Address
        | Type::Signer
        | Type::TypeParam { .. }
        | Type::Function { .. } => {
            // Primitives have known layouts; function value layout depends
            // on actual data, and type parameters have no layout. Nothing to
            // discover.
            Ok(ctx.layout_id(ty).into())
        },
        Type::ImmutRef { inner } | Type::MutRef { inner } => {
            // Refs are fixed-size and have known layout, but the referent's
            // types still need discovery. `ty` was already substituted above,
            // so any  type params in `inner` are concrete, not type arguments
            // to pass here.
            discover_type_metadata(ctx, interner, *inner, EMPTY_TYPE_LIST, visited, descriptors)?;
            Ok(Discovered::Sized(REF_LAYOUT_ID))
        },
        Type::Vector { elem } => {
            let elem_record = discover_type_metadata(
                ctx,
                interner,
                *elem,
                EMPTY_TYPE_LIST,
                visited,
                descriptors,
            )?;
            // A vector descriptor needs the element's slot size and pointer offsets.
            // A `vector<S>` element has one pointer slot even if `S` is too large.
            let descriptor_id = if let Some(id) = ctx.vec_descriptor_for(*elem) {
                Some(id)
            } else {
                match ctx.size_and_align(*elem) {
                    Ok((elem_size, _)) => {
                        let ptr_offsets = type_pointer_offsets(&*ctx, *elem)?
                            .into_iter()
                            .map(FrameOffset)
                            .collect::<Vec<_>>();
                        Some(ctx.publish_vec_descriptor(*elem, elem_size, &ptr_offsets))
                    },
                    Err(NoLayout::TooLarge | NoLayout::NotPublished) => None,
                }
            };
            if let Some(id) = descriptor_id {
                descriptors.vectors.insert(ty, id);
            }
            // A vector can have a GC descriptor without a complete value layout.
            // The value layout also needs the element layout.
            match (elem_record, descriptor_id) {
                (Discovered::TooLarge, Some(_) | None) => {
                    ctx.publish_too_large(ty);
                    Ok(Discovered::TooLarge)
                },
                (Discovered::Sized(elem_id), Some(descriptor_id)) => {
                    let layout = ValueLayout::vector(ty, elem_id, descriptor_id);
                    let id = ctx
                        .publish_layout(layout)
                        .ok_or(LoweringError::LayoutWithoutType)?;
                    Ok(Discovered::Sized(id))
                },
                (Discovered::Sized(_), None) | (Discovered::Deferred, Some(_) | None) => {
                    Ok(Discovered::Deferred)
                },
            }
        },
        Type::Nominal {
            module_id,
            name,
            ty_args: nominal_ty_args,
            ..
        } => {
            // An open nominal (free type parameters) has no publishable
            // layout: its field sizes can depend on the parameters. Defer
            // before publishing anything.
            if !is_closed_type(ty) {
                return Ok(Discovered::Deferred);
            }
            discover_object_resource_types(
                ctx,
                interner,
                *module_id,
                *name,
                *nominal_ty_args,
                visited,
                descriptors,
            )?;
            match ctx.get_fields(module_id, name)? {
                None => {
                    // The context does not have field information for this
                    // nominal (e.g., the module has not been loaded). Treat
                    // like a generic type parameter: defer.
                    Ok(Discovered::Deferred)
                },
                Some(NominalFields::Struct(fields)) => {
                    let fields = subst_field_decls(interner, &fields, *nominal_ty_args)?;

                    // Later fields still need their descriptors even if an earlier
                    // field's layout is unavailable.
                    let mut field_ids = Vec::with_capacity(fields.len());
                    let mut deferred = false;
                    let mut has_too_large_field = false;
                    for field in &fields {
                        match discover_type_metadata(
                            ctx,
                            interner,
                            field.ty,
                            EMPTY_TYPE_LIST,
                            visited,
                            descriptors,
                        )? {
                            Discovered::Sized(id) => field_ids.push(id),
                            Discovered::TooLarge => has_too_large_field = true,
                            Discovered::Deferred => deferred = true,
                        }
                    }

                    // A known oversized field takes precedence over unresolved fields.
                    // A vector field can prevent a struct layout even though
                    // the field itself occupies only a pointer slot.
                    let laid_out = if has_too_large_field {
                        Err(NoLayout::TooLarge)
                    } else if deferred {
                        return Ok(Discovered::Deferred);
                    } else {
                        layout_inline_fields(&*ctx, &fields)
                    };
                    match laid_out {
                        Ok((field_layouts, total, max_align)) => {
                            let value_layout = try_build_inline_value_layout(
                                &*ctx,
                                Some(ty),
                                &field_layouts,
                                &field_ids,
                                total,
                                max_align,
                            )?;
                            let id = ctx
                                .publish_layout(value_layout)
                                .ok_or(LoweringError::LayoutWithoutType)?;
                            Ok(Discovered::Sized(id))
                        },
                        Err(NoLayout::TooLarge) => {
                            ctx.publish_too_large(ty);
                            Ok(Discovered::TooLarge)
                        },
                        // Each field has a sized record here. Its layout ID
                        // must resolve to a table entry.
                        Err(NoLayout::NotPublished) => {
                            Err(LoweringError::LayoutNotPopulated.into())
                        },
                    }
                },
                Some(NominalFields::Enum(variants)) => {
                    // An enum is an 8-byte heap pointer at the type level.
                    //
                    // TODO(correctness): the enum value layout carries no fixed
                    // BCS size, so the gas-metering / serialized-size paths do
                    // not yet account for enums.
                    let mut variant_layouts: Vec<Vec<VariantFieldLayout>> =
                        Vec::with_capacity(variants.len());
                    let mut variant_ptr_offsets: Vec<Vec<u32>> = Vec::with_capacity(variants.len());
                    // Collect variant body layouts while every field layout is
                    // available. Publish the bodies together for the enum.
                    let mut variant_value_layouts: Vec<ValueLayout> =
                        Vec::with_capacity(variants.len());
                    let mut max_data_size = 0u32;
                    let mut all_value_layouts = true;
                    // Visit all variants to discover their nested types. A known
                    // oversized variant takes precedence over unresolved variants.
                    let mut too_large = false;
                    let mut unresolved = false;

                    for variant in &variants {
                        // Substitute each field type by the enum's own type
                        // args (mirrors the Struct arm), then recurse so nested
                        // vec/struct/enum descriptors and layouts get published,
                        // capturing each field's layout id.
                        let fields =
                            subst_field_decls(interner, &variant.fields, *nominal_ty_args)?;
                        let mut field_ids = Vec::with_capacity(fields.len());
                        let mut has_field_without_layout = false;
                        for field in &fields {
                            match discover_type_metadata(
                                ctx,
                                interner,
                                field.ty,
                                EMPTY_TYPE_LIST,
                                visited,
                                descriptors,
                            )? {
                                Discovered::Sized(id) => field_ids.push(id),
                                Discovered::TooLarge => too_large = true,
                                Discovered::Deferred => has_field_without_layout = true,
                            }
                        }
                        if too_large {
                            continue;
                        }

                        // Per-variant layout: offsets are data-region-relative
                        // (0-based after the tag).
                        let (variant_layout, variant_size, variant_align) =
                            match layout_inline_fields(&*ctx, &fields) {
                                Ok(laid_out) => laid_out,
                                Err(NoLayout::TooLarge) => {
                                    too_large = true;
                                    continue;
                                },
                                Err(NoLayout::NotPublished) => {
                                    unresolved = true;
                                    continue;
                                },
                            };
                        max_data_size = max_data_size.max(variant_size);
                        // A variant with an unavailable slot layout blocks descriptor publication.
                        if unresolved {
                            continue;
                        }
                        // GC pointer offsets: each field's inner pointer offsets
                        // shifted by the field's offset within the data region.
                        let ptr_offsets = shifted_field_pointer_offsets(
                            &*ctx,
                            variant_layout.iter().map(|field| (field.offset, field.ty)),
                        )?;

                        if all_value_layouts {
                            if has_field_without_layout {
                                all_value_layouts = false;
                            } else {
                                variant_value_layouts.push(try_build_inline_value_layout(
                                    &*ctx,
                                    None,
                                    &variant_layout,
                                    &field_ids,
                                    variant_size,
                                    variant_align,
                                )?);
                            }
                        }

                        variant_layouts.push(variant_layout);
                        variant_ptr_offsets.push(ptr_offsets);
                    }

                    // The heap object holds an 8-byte tag and the largest variant body,
                    // with the total rounded up to 8 bytes.
                    let mut object = LayoutCursor::starting_at(ENUM_DATA_OFFSET as u32);
                    let object_size = if too_large {
                        Err(TooLarge)
                    } else {
                        object
                            .place(max_data_size, 1)
                            .and_then(|_| object.align_to(8))
                    };
                    let Ok(size) = object_size else {
                        ctx.publish_too_large(ty);
                        return Ok(Discovered::TooLarge);
                    };

                    if !unresolved {
                        let descriptor_id =
                            ctx.publish_enum_descriptor(ty, size, variant_ptr_offsets);
                        descriptors.enum_layouts.insert(ty, EnumLayout {
                            descriptor_id,
                            variants: variant_layouts,
                        });

                        // A complete enum value layout needs every variant body.
                        // Keying the bodies by enum type lets rediscovery reuse their IDs.
                        if all_value_layouts {
                            debug_assert_eq!(variant_value_layouts.len(), variants.len());
                            let variant_ids =
                                ctx.publish_variant_layouts(ty, variant_value_layouts);
                            let variant_layouts = variants
                                .iter()
                                .zip(variant_ids.iter())
                                .map(|(variant, &id)| VariantValueLayout {
                                    name: variant.name,
                                    id,
                                })
                                .collect::<Box<[_]>>();
                            let value_layout =
                                ValueLayout::frozen_enum(ty, descriptor_id, variant_layouts, size);
                            let id = ctx
                                .publish_layout(value_layout)
                                .ok_or(LoweringError::LayoutWithoutType)?;
                            return Ok(Discovered::Sized(id));
                        }
                    }

                    // The enum's variant bodies are not all resolvable yet, so
                    // defer its value layout (mirrors a deferred struct). Only
                    // reachable in the partial-load module pre-pass, never in
                    // per-function lowering.
                    Ok(Discovered::Deferred)
                },
            }
        },
    }
}
