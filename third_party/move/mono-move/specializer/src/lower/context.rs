// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Context for lowering stackless exec IR to micro-ops.
//!
//! Builds frame layout information (slot offsets/sizes) needed by the lowerer.
//! All lookups are O(1) via indexed Vecs — no maps.

use super::LoweringError;
use crate::{
    lower::{
        gc_layout::{derive_frame_layout, pointer_map_of_types},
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
    align_up_u32, checked_align_up_u32,
    interner::{InternedFunctionRef, InternedIdentifier, InternedModuleId, TypeSubstitutionError},
    native::{NativeIdx, NativeResolver},
    next_captured_value_offset,
    types::{
        is_closed_type, strip_ref, view_type, view_type_list, InternedType, InternedTypeList, Type,
        EMPTY_TYPE_LIST,
    },
    value_layout::REF_LAYOUT_ID,
    BcsSize, Code, DescriptorId, FieldDecl, FieldValueLayout, FrameLayoutInfo, FrameOffset,
    FrameworkSymbols, Function, Interner, LayoutFlags, LayoutId, LayoutProvider, NominalFields,
    PerturbConfig, PerturbRng, PointerMap, PreparedModule, SizedSlot, SortedSafePointEntries,
    VMInternalError, VMResult, ValueLayout, VariantValueLayout, FRAME_METADATA_SIZE, MAX_ALIGN,
};
use move_binary_format::{
    access::ModuleAccess,
    file_format::{FunctionHandleIndex, VariantFieldHandleIndex},
};
use move_core_types::{account_address::AccountAddress, function::ClosureMask, ident_str};
use shared_dsa::{UnorderedMap, UnorderedSet};

/// Alignment the frame's data region (params + locals + scratch) is rounded to.
const FRAME_ALIGN: u32 = MAX_ALIGN as u32;

/// Reserves `size` bytes for a scratch/box slot at the current end of the frame
/// data region (rounded up to [`FRAME_ALIGN`]), advances `frame_data_size` past
/// it, and returns the slot's offset.
fn reserve_slot(frame_data_size: &mut u32, size: u32) -> FrameOffset {
    let offset = align_up_u32(*frame_data_size, FRAME_ALIGN);
    *frame_data_size = offset + size;
    FrameOffset(offset)
}

/// Size in bytes of `ty`. Errors when the type is not sized; `label`
/// identifies the value in the error message.
pub fn concrete_type_size(
    layouts: &dyn LayoutProvider,
    ty: InternedType,
    label: &'static str,
) -> VMResult<u32> {
    let (size, _) = layouts
        .size_and_align(ty)
        .ok_or(LoweringError::NoConcreteSize { label })?;
    Ok(size)
}

/// Byte width of the pointee of reference type `ref_ty`. Errors when `ref_ty`
/// is not a reference, or when its pointee is not sized.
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

/// Records the struct descriptor for `ty`, reusing a published ID when available.
/// An uncached type without a known size contributes no descriptor.
fn publish_struct_descriptor_for(
    ctx: &impl SpecializerContext,
    ty: InternedType,
    descriptors: &mut UnorderedMap<InternedType, DescriptorId>,
) -> VMResult<()> {
    if let Some(id) = ctx.struct_descriptor_for(ty) {
        descriptors.insert(ty, id);
        return Ok(());
    }
    let Some((size, _)) = ctx.size_and_align(ty) else {
        return Ok(());
    };
    let pointers = PointerMap::of_type(ctx, ty).map_err(LoweringError::from)?;
    let id = ctx.publish_struct_descriptor(ty, size, pointers);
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

/// Captured-data layout of one `PackClosure`. Distinguishes the three cases the
/// build pass must act on, so it needn't re-derive them from the mask.
#[derive(Clone, Copy)]
pub enum CapturedDataLayout {
    /// Closure captures nothing; no captured-data object is allocated.
    NonCapturing,
    /// Concrete capturing closure with its resolved captured-data layout.
    Capturing(ClosureCapturedInfo),
    /// A captured type has no layout, which only an open type can lack. The
    /// module-wide discovery pass walks generic functions and reaches it;
    /// lowering an instantiated function never should.
    NotDerivable,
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
    /// End offset of the home-slot region; feeds `callee_base`.
    pub frame_data_size: u32,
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
    /// Concrete `vector<T>` -> the descriptor published for its element.
    ///
    /// Invariant: contains an entry for every vector type used in this
    /// function.
    pub vec_descriptors: UnorderedMap<InternedType, DescriptorId>,
    /// Concrete resource or box type -> its struct descriptor.
    ///
    /// Invariant: contains an entry for every resource type used in this
    /// function.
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
/// Distinct from the `Err` return: internal-invariant violations stay on
/// the `Err` path because they indicate a real bug. `Skipped` is reserved
/// for "this function is out of scope for the current lowering, on purpose".
pub enum BuildContextOutcome<'a> {
    Built(LoweringContext<'a>),
    Skipped(&'static str),
}

/// Outcome of attempting to lower a function: either a fully lowered
/// [`Function`] was produced, or lowering was skipped for an
/// out-of-scope feature. Mirrors [`BuildContextOutcome`]: `Skipped` is a
/// non-fatal "not yet supported," while internal-invariant violations
/// still travel on the `Err` path.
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

/// Try to build a [`LoweringContext`] for a monomorphic function. The home
/// slot layout is randomized when `perturb` sets a layout seed.
///
/// Returns:
///
/// - `Ok(Built(ctx))` on success.
/// - `Ok(Skipped(reason))` if any type can't be handled — the reason
///   is a short label shown in the snapshot baseline.
/// - `Err(_)` for internal-invariant failures (real bugs).
pub fn try_build_context<'a>(
    module_ir: &'a ModuleIR,
    func_ir: &FunctionIR,
    ty_args: InternedTypeList,
    interner: &'a impl Interner,
    layouts: &'a dyn LayoutProvider,
    descriptors: LoweringDescriptors,
    natives: &dyn NativeResolver,
    perturb: PerturbConfig,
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
    let Some(mut home_slots) = layout_slots(layouts, 0, view_type_list(home_list)) else {
        return Ok(BuildContextOutcome::Skipped("not all types are concrete"));
    };
    // The optimizer may remove copies from a home slot when `is_bitwise_copy_type` accepts
    // its type. Values in that slot must have no owned heap pointers to clone.
    if cfg!(debug_assertions) {
        for (generic_ty, ty) in func_ir
            .home_slot_types
            .iter()
            .zip(view_type_list(home_list))
        {
            // Copying a reference copies only the pointer recorded in its pointer map.
            if matches!(view_type(*ty), Type::ImmutRef { .. } | Type::MutRef { .. }) {
                continue;
            }
            if module_ir.module.is_bitwise_copy_type(*generic_ty) {
                let pointers = PointerMap::of_type(layouts, *ty).map_err(LoweringError::from)?;
                assert!(
                    pointers.is_empty(),
                    "bitwise-copy slot type has owned heap pointers"
                );
            }
        }
    }
    // `frame_data_size` must be `FRAME_ALIGN`-aligned so that
    // `callee_base = frame_data_size + FRAME_METADATA_SIZE` is also
    // aligned (the runtime writes saved pc/fp/func_id as `u64`s
    // starting at `frame_data_size`).
    let mut frame_data_size = align_up_u32(
        home_slots.last().map(|s| s.offset.0 + s.size).unwrap_or(0),
        FRAME_ALIGN,
    );
    // Keep the default layout if the randomized home region exceeds the allowed range.
    if let Some(seed) = perturb.layout_seed()
        && let Some(end) = randomize_home_layout(
            &mut home_slots,
            usize::from(func_ir.num_params),
            PerturbRng::new(seed, u64::from(func_ir.def_idx.0)),
        )
    {
        frame_data_size = end;
    }

    // 3. Build `return_slots` from this function's own signature.
    let own_ret_list = module_ir
        .module
        .function_signature_at(func_ir.handle_idx)
        .returns;
    let own_ret_list = interner.subst_type_list(own_ret_list, ty_args)?;
    let Some(return_slots) = layout_slots(layouts, 0, view_type_list(own_ret_list)) else {
        return Ok(BuildContextOutcome::Skipped("not all types are concrete"));
    };

    // The return values are written at offsets [0, ret_size) of the function's
    // own frame. They share storage with the args/locals region (the calling
    // convention reuses that space on return), so `args_and_locals_size` must
    // be ≥ ret_size — otherwise the return writes would land in frame metadata.
    // Leaf functions with no params/locals but a non-empty return signature
    // trip this without the bump.
    let ret_end = align_up_u32(
        return_slots
            .last()
            .map(|s| s.offset.0 + s.size)
            .unwrap_or(0),
        FRAME_ALIGN,
    );
    if ret_end > frame_data_size {
        frame_data_size = ret_end;
    }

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
    let resource_box_slot = needs_resource_box_slot.then(|| reserve_slot(&mut frame_data_size, 8));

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
            // Skip the whole function when any enum op references an enum whose
            // layout was not derivable.
            return Ok(BuildContextOutcome::Skipped("enum layout not derivable"));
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
    let enum_ptr_scratch = needs_enum_ptr_scratch.then(|| reserve_slot(&mut frame_data_size, 8));

    // TODO(perf): we need to revisit the complexity and performance of this function
    // after support for generic monomorphization is in place.
    // 6. Lay out every callee-frame region in a single IR-order pass: regular
    //    calls (`Call`) and closures (`PackClosure`/`CallClosure`) are disjoint
    //    instruction kinds writing disjoint outputs, so one walk serves both.
    let callee_base = frame_data_size + FRAME_METADATA_SIZE as u32;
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
                    // Discovery ran under this function's type arguments, so
                    // every capture type is closed and its layout derivable.
                    CapturedDataLayout::NotDerivable => {
                        return Err(LoweringError::CapturedLayoutNotDerivable.into());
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
                let Some(ret_slots) =
                    layout_typed_slots_contiguously(layouts, callee_base, view_type_list(ret_list))
                else {
                    return Ok(BuildContextOutcome::Skipped("not all types are concrete"));
                };
                closure_call_sites.push(ret_slots);
                continue;
            },
            _ => continue,
        };

        let Some(arg_slots) =
            layout_typed_slots_contiguously(layouts, callee_base, view_type_list(param_list))
        else {
            return Ok(BuildContextOutcome::Skipped("not all types are concrete"));
        };
        let Some(ret_slots) =
            layout_typed_slots_contiguously(layouts, callee_base, view_type_list(ret_list))
        else {
            return Ok(BuildContextOutcome::Skipped("not all types are concrete"));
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

/// Lays out a contiguous sequence of typed slots starting at `base`,
/// padding each to its natural alignment.
///
/// Returns `None` if any type is not sized.
fn layout_typed_slots_contiguously(
    layouts: &dyn LayoutProvider,
    base: u32,
    types: &[InternedType],
) -> Option<Vec<TypedSlot>> {
    let mut slots = Vec::with_capacity(types.len());
    let mut offset = base;
    for &ty in types {
        let (size, align) = layouts.size_and_align(ty)?;
        offset = align_up_u32(offset, align);
        slots.push(TypedSlot {
            slot: SizedSlot {
                offset: FrameOffset(offset),
                size,
                align,
            },
            ty,
        });
        offset += size;
    }
    Some(slots)
}

/// Discards the type tags from [`layout_typed_slots_contiguously`].
/// Currently the only layout strategy used; callers whose correctness
/// doesn't depend on contiguous layout (e.g., home slots, where a
/// future bin-packer could shrink the frame) could be migrated to a
/// non-contiguous strategy without affecting arg/ret callers.
fn layout_slots(
    layouts: &dyn LayoutProvider,
    base: u32,
    types: &[InternedType],
) -> Option<Vec<SizedSlot>> {
    Some(
        layout_typed_slots_contiguously(layouts, base, types)?
            .into_iter()
            .map(|ts| ts.slot)
            .collect(),
    )
}

/// Shuffles and pads non-parameter home slots. Parameter offsets stay fixed so
/// callers can place arguments using only the function signature. The returned
/// end includes alignment to [`FRAME_ALIGN`] and random trailing padding.
///
/// If the computed end would reach or exceed [`RANDOMIZED_HOME_END_LIMIT`],
/// returns `None` and preserves every slot offset.
#[inline]
fn randomize_home_layout(
    slots: &mut [SizedSlot],
    num_params: usize,
    mut rng: PerturbRng,
) -> Option<u32> {
    // Parameters come first and are contiguous, so the last one ends them. Its
    // end cannot overflow: `layout_slots` computed it.
    let mut cursor = slots
        .iter()
        .take(num_params)
        .next_back()
        .map_or(0, |slot| slot.offset.0 + slot.size);
    // Fisher-Yates shuffle of the non-parameter slots.
    let mut order: Vec<usize> = (num_params..slots.len()).collect();
    for position in (1..order.len()).rev() {
        // Below `position + 1`, so the value fits in `usize`.
        let other = rng.below(position as u64 + 1) as usize;
        order.swap(position, other);
    }
    // The new offsets, in `order`, committed only once all of them fit.
    let mut offsets = Vec::with_capacity(order.len());
    for &index in &order {
        let slot = &slots[index];
        let padded = cursor.checked_add(random_padding(&mut rng))?;
        let offset = checked_align_up_u32(padded, slot.align)?;
        cursor = offset.checked_add(slot.size)?;
        offsets.push(offset);
    }
    // Slots are placed at increasing offsets, so `cursor` is the largest end.
    let end = checked_align_up_u32(cursor, FRAME_ALIGN)?.checked_add(random_padding(&mut rng))?;
    if end >= RANDOMIZED_HOME_END_LIMIT {
        return None;
    }
    for (index, offset) in order.into_iter().zip(offsets) {
        slots[index].offset = FrameOffset(offset);
    }
    Some(end)
}

/// Exclusive upper bound on the randomized home region. Return slots overlap
/// that region starting at offset zero. Lowering takes the larger end, then
/// adds scratch slots, frame metadata, and callee slots with unchecked `u32`
/// arithmetic. The bound leaves room for those additions.
const RANDOMIZED_HOME_END_LIMIT: u32 = 1 << 30;

/// Padding of a randomized slot layout: 0 to 3 times [`FRAME_ALIGN`], which
/// keeps every offset's alignment.
#[inline]
fn random_padding(rng: &mut PerturbRng) -> u32 {
    // At most 3, so neither the cast nor the product overflows.
    rng.below(4) as u32 * FRAME_ALIGN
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

    /// Returns the descriptor for vectors of `elem_ty`, publishing it on first use.
    /// `elem_size` gives the stride and `elem_pointers` describes one element.
    fn publish_vec_descriptor(
        &self,
        elem_ty: InternedType,
        elem_size: u32,
        elem_pointers: PointerMap,
    ) -> DescriptorId;

    /// Returns the already-published vector-descriptor id for `elem_ty`,
    /// or `None` if no descriptor has been published yet.
    fn vec_descriptor_for(&self, elem_ty: InternedType) -> Option<DescriptorId>;

    /// Returns the descriptor for `enum_ty`, publishing it on first use. `size`
    /// includes the 8-byte tag. Each variant map starts immediately after the tag.
    fn publish_enum_descriptor(
        &self,
        enum_ty: InternedType,
        size: u32,
        variant_pointers: Vec<PointerMap>,
    ) -> DescriptorId;

    /// Returns the descriptor for `values_size` bytes of captured values.
    /// Pointer-free captures use `TRIVIAL_DESCRIPTOR_ID`. All other captures share
    /// descriptors by pointer map.
    fn publish_captured_data_descriptor(
        &self,
        values_size: u32,
        pointers: &PointerMap,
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

    /// Publishes `layout` for the type it was built for and returns its
    /// assigned id. Idempotent. [`None`] if the layout carries no type, which
    /// only variant bodies and the reserved reference and function layouts do.
    fn publish_layout(&self, layout: ValueLayout) -> Option<LayoutId>;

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

    /// Looks up the published struct descriptor for `struct_ty`.
    fn struct_descriptor_for(&self, struct_ty: InternedType) -> Option<DescriptorId>;

    /// Returns the descriptor for a `struct_ty` resource stored on the heap by
    /// `move_to`, publishing it on first use. `size` and `pointers` describe the
    /// payload.
    fn publish_struct_descriptor(
        &self,
        struct_ty: InternedType,
        size: u32,
        pointers: PointerMap,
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

/// Attempts to lower a function. A layout seed in `perturb` randomizes the
/// home slot layout.
///
/// `descriptors` must contain an entry for every vector type, every resource
/// type, and every capturing closure target mentioned in `func_ir` (produced
/// by the discovery pass; see [`LoweringDescriptors`]).
///
/// Returns:
///
/// - `Ok(LoweringOutcome::Built(f))` on success.
/// - `Ok(LoweringOutcome::Skipped(reason))` when `try_build_context`
///   reports an out-of-scope shape. The caller decides how to handle
///   this: today, the loader surfaces it as a load-time error while
///   keeping any side-effects (side-loaded dependencies, gas charges)
///   that earlier phases already committed to the read-set.
/// - `Err(_)` for internal-invariant violations and other real bugs.
pub fn try_lower_function(
    module_ir: &ModuleIR,
    func_ir: &FunctionIR,
    ty_args: InternedTypeList,
    interner: &impl Interner,
    layouts: &dyn LayoutProvider,
    descriptors: LoweringDescriptors,
    natives: &dyn NativeResolver,
    perturb: PerturbConfig,
) -> VMResult<LoweringOutcome> {
    let ctx = match try_build_context(
        module_ir,
        func_ir,
        ty_args,
        interner,
        layouts,
        descriptors,
        natives,
        perturb,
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
        frame_layout: FrameLayoutInfo::new(derived.pointers),
        safe_point_layouts: SortedSafePointEntries::new(safe_points),
    }))
}

/// Walks every type reachable from each function in `module_ir` and publishes
/// the layout metadata lowering needs:
///   - type sizes, alignments,
///   - field offsets for structs,
///   - vector descriptors (one per unique `vector<T>` element type).
///
/// Returns the `InternedType -> DescriptorId` map for any vector types
/// encountered.
///
/// Note that generic types or types from out-of-scope modules may remain
/// unresolved, in which case the corresponding layouts simply aren't published.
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

/// Publishes the layout and struct descriptor of the resource type `ty`, so a
/// global-storage read of it can be materialized outside lowered code.
/// Returns whether the layout could be published.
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
    Ok(layout.is_some())
}

/// Discovers the layout of the resource type `ty` under `ty_args` and
/// publishes its struct descriptor, so a global-storage read of it can be
/// materialized as a GC-traceable heap object.
fn discover_resource_type(
    ctx: &mut impl SpecializerContext,
    interner: &impl Interner,
    ty: InternedType,
    ty_args: InternedTypeList,
    visited: &mut UnorderedSet<InternedType>,
    descriptors: &mut LoweringDescriptors,
) -> VMResult<Option<LayoutId>> {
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
/// 8-aligned for the GC; `values_size` and the descriptor's pointer map
/// reflect that padded layout.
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
    let mut cursor = 0usize;
    let mut max_align = 1u32;
    let mut fields = vec![];
    let mut field_ids = vec![];
    for (i, &ty) in view_type_list(captured_list).iter().enumerate() {
        // The capture types are already substituted, so the walk needs no
        // further type arguments. Everything below reads the layout it
        // publishes.
        let Some(id) =
            discover_type_metadata(ctx, interner, ty, EMPTY_TYPE_LIST, visited, descriptors)?
        else {
            return Ok(CapturedDataLayout::NotDerivable);
        };
        let layout = ctx.layout(id).ok_or(LoweringError::LayoutIdUnresolved)?;
        let (size, align) = (layout.size, layout.align);
        let (offset, next) = next_captured_value_offset(cursor, size as usize, align as usize);
        // Captures have no names, so they are named by position.
        let name = CAPTURE_FIELD_NAMES
            .get(i)
            .copied()
            .ok_or(LoweringError::CapturedValuesOverflow)?;
        fields.push(VariantFieldLayout {
            offset: u32::try_from(offset).map_err(|_| LoweringError::CapturedValuesOverflow)?,
            size,
            ty,
            name: InternedIdentifier::from_static(name),
        });
        field_ids.push(Some(id));
        max_align = max_align.max(align);
        cursor = next;
    }
    let values_size = u32::try_from(cursor).map_err(|_| LoweringError::CapturedValuesOverflow)?;
    // Every field has a layout, so the aggregate always builds.
    let layout =
        try_build_inline_value_layout(&*ctx, None, &fields, &field_ids, values_size, max_align)?
            .ok_or(LoweringError::CapturedLayoutNotDerivable)?;
    let layout_id = ctx.publish_captured_values_layout(captured_list, layout);
    // The GC traces exactly the pointers the captured values' layout holds.
    let pointers = PointerMap::of_value(&*ctx, layout_id).map_err(LoweringError::from)?;
    let descriptor_id = ctx.publish_captured_data_descriptor(values_size, &pointers);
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

/// Accumulate the inline byte layout of `decls` (in declaration order): (each
/// field's variant field layout, the region's total size, and its max
/// alignment).
/// Returns `None` if any field type is not sized or the running
/// offset/total overflows `u32`.
///
/// Invariant: fields are laid out in declaration order, by the same rule as
/// call arguments and returns. `Pack`/`Unpack` lowering relies on this to emit
/// copies in forward or reverse order.
///
/// Note: If we ever end up reordering fields in the future, we may need to
/// lower `Pack`/`Unpack` with `parallel_copy::emit_parallel_copy`; otherwise
/// valid code fails with `NotOverlapSafe`.
fn layout_inline_fields(
    layouts: &dyn LayoutProvider,
    decls: &[FieldDecl],
) -> Option<(Vec<VariantFieldLayout>, u32, u32)> {
    let mut offset = 0u32;
    let mut max_align = 1u32;
    let mut fields = Vec::with_capacity(decls.len());
    for decl in decls {
        let (size, align) = layouts.size_and_align(decl.ty)?;
        offset = checked_align_up_u32(offset, align)?;
        max_align = max_align.max(align);
        fields.push(VariantFieldLayout {
            offset,
            size,
            ty: decl.ty,
            name: decl.name,
        });
        offset = offset.checked_add(size)?;
    }
    let total = checked_align_up_u32(offset, max_align)?;
    Some((fields, total, max_align))
}

/// Builds the [`ValueLayout`] for an inline aggregate — a struct, or one enum
/// variant body — from its field layouts and the published layout id of each
/// field. `ty` is the struct's type, or [`None`] for a variant body.
/// `total`/`align` are the aggregate's in-memory size and alignment.
///
/// Returns `Ok(None)` when any field's layout is not yet published (the
/// aggregate is deferred, mirroring a deferred struct). Errors only on an
/// internal inconsistency (a published id that does not resolve to a layout).
fn try_build_inline_value_layout(
    ctx: &impl SpecializerContext,
    ty: Option<InternedType>,
    field_layouts: &[VariantFieldLayout],
    field_ids: &[Option<LayoutId>],
    total: u32,
    align: u32,
) -> VMResult<Option<ValueLayout>> {
    let mut layout_fields = Vec::with_capacity(field_layouts.len());
    let mut bcs_size = BcsSize::Fixed(0);
    let mut packed_size: u64 = 0;
    let mut fields_no_pointers_no_padding = true;
    let mut all_bytes_valid = true;
    for (field, &fid) in field_layouts.iter().zip(field_ids) {
        // A field can be sized yet still lack a published layout (e.g. a
        // `vector<T>` whose element layout is deferred). Defer the aggregate.
        let Some(id) = fid else {
            return Ok(None);
        };
        let Some(child) = ctx.layout(id) else {
            return Err(VMInternalError::new(LoweringError::LayoutIdUnresolved));
        };
        layout_fields.push(FieldValueLayout {
            offset: field.offset,
            id,
            name: field.name,
        });
        bcs_size = bcs_size.followed_by(child.bcs_size);
        packed_size = packed_size.saturating_add(child.size as u64);
        fields_no_pointers_no_padding &= child.has_no_pointers_no_padding();
        all_bytes_valid &= child.all_byte_patterns_valid();
    }

    // `NO_POINTERS_NO_PADDING` holds exactly when every field is pointer- and
    // padding-free and the fields fill all `total` bytes without alignment gaps.
    // A fixed BCS size is not a substitute: a `signer` has no pointers or
    // padding, but its BCS size is only a lower bound.
    let mut flags = LayoutFlags::empty();
    if fields_no_pointers_no_padding && packed_size == total as u64 {
        flags |= LayoutFlags::NO_POINTERS_NO_PADDING;
        // Raw-copy deserialization only when no field reaches a `bool`, which
        // needs per-byte validation that a single `memcpy` would skip.
        if all_bytes_valid {
            flags |= LayoutFlags::ALL_BYTE_PATTERNS_VALID;
        }
    }
    let layout = ValueLayout::struct_layout(
        ctx,
        ty,
        total,
        align,
        bcs_size,
        flags,
        layout_fields.into_boxed_slice(),
    )
    .map_err(LoweringError::from)?;
    Ok(Some(layout))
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

/// Recursive post-order DFS that visits every nominal reachable from the given
/// type and, as a side effect, publishes its GC vector descriptors and
/// `ValueLayout`s. Returns the type's [`LayoutId`] when one could be built, or
/// `None` when it is deferred.
///
/// Additionally, for each `Type::Vector` reached, recurses into the element
/// type, then publishes a vector descriptor and records the assigned
/// `DescriptorId` in `descriptors`.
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
) -> VMResult<Option<LayoutId>> {
    let ty = interner.subst_type(ty, ty_args)?;
    if !visited.insert(ty) {
        return Ok(ctx.layout_id(ty));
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
            Ok(ctx.layout_id(ty))
        },
        Type::ImmutRef { inner } | Type::MutRef { inner } => {
            // Refs are fixed-size and have known layout, but the referent's
            // types still need discovery. `ty` was already substituted above,
            // so any  type params in `inner` are concrete, not type arguments
            // to pass here.
            discover_type_metadata(ctx, interner, *inner, EMPTY_TYPE_LIST, visited, descriptors)?;
            Ok(Some(REF_LAYOUT_ID))
        },
        Type::Vector { elem } => {
            let elem_id = discover_type_metadata(
                ctx,
                interner,
                *elem,
                EMPTY_TYPE_LIST,
                visited,
                descriptors,
            )?;
            // Get or publish the GC descriptor for the element.
            let descriptor_id = if let Some(id) = ctx.vec_descriptor_for(*elem) {
                Some(id)
            } else if let Some((elem_size, _)) = ctx.size_and_align(*elem) {
                let elem_pointers =
                    PointerMap::of_type(&*ctx, *elem).map_err(LoweringError::from)?;
                Some(ctx.publish_vec_descriptor(*elem, elem_size, elem_pointers))
            } else {
                None
            };
            if let Some(id) = descriptor_id {
                descriptors.vectors.insert(ty, id);
            }
            // Publish the vector layout only when both the element layout and
            // the descriptor are available, so `descriptor_id` is always valid on
            // the layout.
            match (elem_id, descriptor_id) {
                (Some(elem_id), Some(descriptor_id)) => {
                    let layout = ValueLayout::vector(ty, elem_id, descriptor_id);
                    let id = ctx
                        .publish_layout(layout)
                        .ok_or(LoweringError::LayoutWithoutType)?;
                    Ok(Some(id))
                },
                _ => Ok(None),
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
                return Ok(None);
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
                    Ok(None)
                },
                Some(NominalFields::Struct(fields)) => {
                    let fields = subst_field_decls(interner, &fields, *nominal_ty_args)?;

                    // Recurse on every field unconditionally (a deferred or
                    // unsized field must not stop discovery of later fields'
                    // descriptors), collecting each field's layout id.
                    let mut field_ids = Vec::with_capacity(fields.len());
                    for f in &fields {
                        field_ids.push(discover_type_metadata(
                            ctx,
                            interner,
                            f.ty,
                            EMPTY_TYPE_LIST,
                            visited,
                            descriptors,
                        )?);
                    }

                    // Best-effort layout computation. If any field is still
                    // not sized (or has no published layout), so is the
                    // nominal type: defer. `None` means a field is not sized.
                    let Some((field_layouts, total, max_align)) =
                        layout_inline_fields(&*ctx, &fields)
                    else {
                        return Ok(None);
                    };
                    // Defer the whole struct if any field's layout is not yet
                    // published (e.g. a `vector<T>` whose element layout is
                    // deferred), before recording any nominal layout.
                    let Some(value_layout) = try_build_inline_value_layout(
                        &*ctx,
                        Some(ty),
                        &field_layouts,
                        &field_ids,
                        total,
                        max_align,
                    )?
                    else {
                        return Ok(None);
                    };
                    let id = ctx
                        .publish_layout(value_layout)
                        .ok_or(LoweringError::LayoutWithoutType)?;
                    Ok(Some(id))
                },
                Some(NominalFields::Enum(variants)) => {
                    // An enum is an 8-byte heap pointer at the type level.
                    //
                    // TODO(correctness): the enum value layout carries no fixed
                    // BCS size, so the gas-metering / serialized-size paths do
                    // not yet account for enums.
                    let mut variant_layouts: Vec<Vec<VariantFieldLayout>> =
                        Vec::with_capacity(variants.len());
                    let mut variant_pointers: Vec<PointerMap> = Vec::with_capacity(variants.len());
                    // One struct layout per variant body, for the enum value
                    // layout. Collected (not yet published) while every
                    // variant's fields have a published layout; abandoned on the
                    // first miss. Published as one keyed set after the loop.
                    let mut variant_value_layouts: Vec<ValueLayout> =
                        Vec::with_capacity(variants.len());
                    let mut max_data_size = 0u32;
                    let mut all_value_layouts = true;

                    for variant in &variants {
                        // Substitute each field type by the enum's own type
                        // args (mirrors the Struct arm), then recurse so nested
                        // vec/struct/enum descriptors and layouts get published,
                        // capturing each field's layout id.
                        let fields =
                            subst_field_decls(interner, &variant.fields, *nominal_ty_args)?;
                        let mut field_ids = Vec::with_capacity(fields.len());
                        for f in &fields {
                            field_ids.push(discover_type_metadata(
                                ctx,
                                interner,
                                f.ty,
                                EMPTY_TYPE_LIST,
                                visited,
                                descriptors,
                            )?);
                        }

                        // Per-variant layout: offsets are data-region-relative
                        // (0-based after the tag).
                        let Some((variant_layout, variant_size, variant_align)) =
                            layout_inline_fields(&*ctx, &fields)
                        else {
                            return Ok(None);
                        };
                        // Offsets start after the enum tag.
                        let pointers = pointer_map_of_types(
                            &*ctx,
                            variant_layout.iter().map(|field| (field.offset, field.ty)),
                        )?;

                        // Build + publish this variant's value layout (a struct
                        // over its fields). Once any variant defers, stop — the
                        // enum value layout cannot be built.
                        if all_value_layouts {
                            match try_build_inline_value_layout(
                                &*ctx,
                                None,
                                &variant_layout,
                                &field_ids,
                                variant_size,
                                variant_align,
                            )? {
                                Some(layout) => variant_value_layouts.push(layout),
                                None => all_value_layouts = false,
                            }
                        }

                        max_data_size = max_data_size.max(variant_size);
                        variant_layouts.push(variant_layout);
                        variant_pointers.push(pointers);
                    }

                    // Publish the enum descriptor + field layout only when the
                    // total size fits `u32`. Otherwise nothing is published for
                    // the enum.
                    if let Some(size) = 8u32
                        .checked_add(max_data_size)
                        .and_then(|data_end| checked_align_up_u32(data_end, 8))
                    {
                        let descriptor_id = ctx.publish_enum_descriptor(ty, size, variant_pointers);
                        descriptors.enum_layouts.insert(ty, EnumLayout {
                            descriptor_id,
                            variants: variant_layouts,
                        });

                        // Publish the enum value layout when every variant
                        // body resolved. `size` is the heap payload (tag + widest
                        // variant region, 8-aligned) the allocator needs. The
                        // variant bodies are published as one set keyed by the
                        // enum type (idempotent), so re-discovering the enum
                        // reuses them rather than orphaning a fresh set.
                        if all_value_layouts {
                            debug_assert_eq!(variant_value_layouts.len(), variants.len());
                            let bcs_size = BcsSize::enum_of_variants(
                                variant_value_layouts.iter().map(|layout| layout.bcs_size),
                            );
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
                            let value_layout = ValueLayout::frozen_enum(
                                ty,
                                descriptor_id,
                                variant_layouts,
                                size,
                                bcs_size,
                            );
                            let id = ctx
                                .publish_layout(value_layout)
                                .ok_or(LoweringError::LayoutWithoutType)?;
                            return Ok(Some(id));
                        }
                    }

                    // The enum's variant bodies are not all resolvable yet, so
                    // defer its value layout (mirrors a deferred struct). Only
                    // reachable in the partial-load module pre-pass, never in
                    // per-function lowering.
                    Ok(None)
                },
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mono_move_core::{
        types::{ADDRESS_TY, BOOL_TY, U128_TY, U16_TY, U256_TY, U32_TY, U64_TY, U8_TY},
        ValueLayoutTable,
    };
    use std::collections::BTreeSet;

    /// Three parameters followed by locals of mixed sizes and alignments.
    const NUM_PARAMS: usize = 3;
    const HOME_TYPES: [InternedType; 12] = [
        U8_TY, U64_TY, BOOL_TY, U128_TY, U8_TY, ADDRESS_TY, U16_TY, U32_TY, U64_TY, BOOL_TY,
        U256_TY, U16_TY,
    ];

    fn default_slots(types: &[InternedType]) -> Vec<SizedSlot> {
        layout_slots(&ValueLayoutTable::new(), 0, types).expect("primitive types are concrete")
    }

    /// The randomized layout of `types` for `seed` and `stream`: the slots and
    /// the end of the home region.
    fn randomized(
        types: &[InternedType],
        num_params: usize,
        seed: u64,
        stream: u64,
    ) -> (Vec<SizedSlot>, u32) {
        let mut slots = default_slots(types);
        let end = randomize_home_layout(&mut slots, num_params, PerturbRng::new(seed, stream))
            .expect("a small frame fits in u32");
        (slots, end)
    }

    fn offsets(slots: &[SizedSlot]) -> Vec<u32> {
        slots.iter().map(|slot| slot.offset.0).collect()
    }

    fn largest_end(slots: &[SizedSlot]) -> u32 {
        slots
            .iter()
            .map(|slot| slot.offset.0 + slot.size)
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn randomized_layout_keeps_parameters_and_places_every_slot_validly() {
        let default = default_slots(&HOME_TYPES);
        let param_end = default[NUM_PARAMS - 1].offset.0 + default[NUM_PARAMS - 1].size;
        for stream in 0..4 {
            for seed in 0..256 {
                let (slots, end) = randomized(&HOME_TYPES, NUM_PARAMS, seed, stream);
                let context = format!("seed {seed}, stream {stream}");
                assert_eq!(
                    slots[..NUM_PARAMS],
                    default[..NUM_PARAMS],
                    "{context}: parameters moved"
                );
                assert!(end.is_multiple_of(FRAME_ALIGN), "{context}: unaligned end");
                assert!(
                    end <= align_up_u32(largest_end(&slots), FRAME_ALIGN) + 3 * FRAME_ALIGN,
                    "{context}: more padding after the slots than allowed"
                );
                assert_eq!(slots.len(), HOME_TYPES.len());
                for (index, (slot, default_slot)) in slots.iter().zip(&default).enumerate() {
                    assert_eq!(
                        (slot.size, slot.align),
                        (default_slot.size, default_slot.align),
                        "{context}: slot {index} is not the slot of its type"
                    );
                    assert!(
                        slot.offset.0.is_multiple_of(slot.align),
                        "{context}: slot {index} unaligned"
                    );
                    assert!(
                        slot.offset.0 + slot.size <= end,
                        "{context}: slot {index} ends past the region"
                    );
                    if index >= NUM_PARAMS {
                        assert!(
                            slot.offset.0 >= param_end,
                            "{context}: slot {index} inside the parameters"
                        );
                    }
                    for (other_index, other) in slots.iter().enumerate().skip(index + 1) {
                        assert!(
                            slot.offset.0 + slot.size <= other.offset.0
                                || other.offset.0 + other.size <= slot.offset.0,
                            "{context}: slots {index} and {other_index} overlap"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn randomized_layout_depends_only_on_the_seed_and_stream() {
        let mut layouts = BTreeSet::new();
        let mut shuffled = false;
        let mut padded_end = false;
        let mut streams_differ = false;
        for seed in 0..32 {
            let (slots, end) = randomized(&HOME_TYPES, NUM_PARAMS, seed, 0);
            assert_eq!(
                randomized(&HOME_TYPES, NUM_PARAMS, seed, 0),
                (slots.clone(), end),
                "seed {seed}"
            );
            streams_differ |= randomized(&HOME_TYPES, NUM_PARAMS, seed, 1) != (slots.clone(), end);
            let local_offsets = &offsets(&slots)[NUM_PARAMS..];
            shuffled |= local_offsets.windows(2).any(|pair| pair[0] > pair[1]);
            padded_end |= end > align_up_u32(largest_end(&slots), FRAME_ALIGN);
            layouts.insert(offsets(&slots));
        }
        assert!(layouts.len() > 1, "every seed gives the same layout");
        assert!(streams_differ, "two streams of a seed give the same layout");
        assert!(shuffled, "no seed reorders the locals");
        assert!(padded_end, "no seed pads before the frame metadata");
    }

    #[test]
    fn randomized_layout_of_parameters_only_or_no_slots() {
        for seed in 0..16 {
            let (slots, end) = randomized(&[U64_TY, U8_TY], 2, seed, 0);
            assert_eq!(offsets(&slots), [0, 8]);
            assert!(end >= 16 && end.is_multiple_of(FRAME_ALIGN), "seed {seed}");
            let (slots, end) = randomized(&[], 0, seed, 0);
            assert!(slots.is_empty());
            assert!(end.is_multiple_of(FRAME_ALIGN), "seed {seed}");
        }
    }

    #[test]
    fn randomized_layout_gives_up_on_a_frame_at_or_beyond_the_limit() {
        let slot = |offset: u32, size: u32| SizedSlot {
            offset: FrameOffset(offset),
            size,
            align: 8,
        };
        let half = u32::MAX / 2 + 1;
        // Parameter count and default layout of each case.
        let too_large = [
            // One parameter, then two locals that together exceed `u32::MAX`.
            (1, vec![slot(0, 8), slot(8, half), slot(8 + half, half)]),
            // One local that alone reaches the limit.
            (0, vec![slot(0, RANDOMIZED_HOME_END_LIMIT)]),
        ];
        // One local that stays below the limit however much padding precedes
        // and follows it.
        let largest_fitting = [slot(0, RANDOMIZED_HOME_END_LIMIT - 64)];
        for seed in 0..64 {
            let rng = || PerturbRng::new(seed, 0);
            for (case, (num_params, original)) in too_large.iter().enumerate() {
                let mut slots = original.clone();
                assert_eq!(
                    randomize_home_layout(&mut slots, *num_params, rng()),
                    None,
                    "seed {seed}, case {case}"
                );
                assert_eq!(
                    &slots, original,
                    "seed {seed}, case {case}: slots changed on failure"
                );
            }
            let mut slots = largest_fitting;
            let end = randomize_home_layout(&mut slots, 0, rng())
                .unwrap_or_else(|| panic!("seed {seed}: the frame is below the limit"));
            assert!(end < RANDOMIZED_HOME_END_LIMIT, "seed {seed}");
            assert!(slots[0].offset.0 + slots[0].size <= end, "seed {seed}");
        }
    }
}
