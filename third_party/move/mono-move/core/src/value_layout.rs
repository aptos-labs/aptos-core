// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Type layouts: a flat, ID-indexed description of a value's shape used to
//! drive layout-sensitive value walks (e.g., BCS size queries, BCS
//! serialization, BCS deserialization into the flat in-memory representation,
//! comparison, and equality).
//!
//! A [`ValueLayout`] is resolved once per concrete type at lowering time and
//! then walked by chasing [`LayoutId`]s, so there is no need for the walk to
//! re-interpret the [`Type`] DAG. Layouts are built in the same pass that
//! publishes GC [`ObjectDescriptor`](crate::ObjectDescriptor)s. The two tables
//! stay separate: descriptors are shallow, must-be-present-now, and live for
//! the value's lifetime (GC reads them out of object headers), while layouts
//! are deep and built on demand. They meet at one point: a [`LayoutKind::Vector`]
//! carries the [`DescriptorId`] so that deserialization can add it to the value
//! header.

use crate::{
    interner::{InternedIdentifier, Interner},
    pointer_map::{PointerMap, PointerMapBuilder, PointerMapError},
    types::{
        intrinsic_slot_size_and_align, view_type, Alignment, InternedType, Size, Type, ADDRESS_TY,
        BOOL_TY, I128_TY, I16_TY, I256_TY, I32_TY, I64_TY, I8_TY, SIGNER_TY, U128_TY, U16_TY,
        U256_TY, U32_TY, U64_TY, U8_TY,
    },
    DescriptorId, MAX_ALIGN,
};
use bitflags::bitflags;
use shared_dsa::UnorderedMap;
use std::{fmt, ops::Deref};

/// Typed index into the program's [`ValueLayout`] table.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct LayoutId(u32);

impl LayoutId {
    /// Builds a layout ID from a table index.
    ///
    /// # Invariant
    ///
    /// - Index must always fit into `u32`.
    #[inline(always)]
    pub const fn from_usize(idx: usize) -> Self {
        debug_assert!(idx <= u32::MAX as usize);
        Self(idx as u32)
    }

    /// Returns the underlying index as `usize`.
    #[inline(always)]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }

    /// Returns the underlying index, as stored in a captured-data object.
    #[inline(always)]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    /// Rebuilds an ID from the `u32` read back out of a captured-data object.
    #[inline(always)]
    pub const fn from_u32(raw: u32) -> Self {
        Self(raw)
    }
}

bitflags! {
    /// Layout flags encoding information about value layouts.
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub struct LayoutFlags: u8 {
        /// This value has no heap pointers and no padding. That is, it can be
        /// serialized in one `memcpy` and compared for equality with `memcmp`.
        const NO_POINTERS_NO_PADDING = 0b0000_0001;
        /// Every byte pattern of this value's in-memory image is a valid value,
        /// so deserialization needs no per-byte validation and can copy the BCS
        /// bytes in one `memcpy`. Holds for integers and addresses. It does not
        /// hold for `bool` (only `0`/`1` are canonical) or `signer` (never
        /// deserializable). An aggregate has this flag only when it has no
        /// padding, no pointers, and no `bool` or `signer` reachable.
        const ALL_BYTE_PATTERNS_VALID = 0b0000_0010;
    }
}

/// The exact BCS size or a lower bound, in bytes, for values of a type.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BcsSize {
    /// Every value encodes to exactly this many bytes.
    Fixed(u32),
    /// A lower bound that may be smaller than the shortest encoding.
    AtLeast(u32),
}

impl BcsSize {
    /// Returns the exact byte count for [`Self::Fixed`].
    pub fn fixed(self) -> Option<u32> {
        match self {
            Self::Fixed(size) => Some(size),
            Self::AtLeast(_) => None,
        }
    }

    /// Returns a lower bound on the byte count of every encoding.
    pub fn lower_bound(self) -> u32 {
        match self {
            Self::Fixed(size) | Self::AtLeast(size) => size,
        }
    }

    /// Adds the sizes of consecutive encodings, such as struct fields.
    /// The result is fixed only if both inputs are fixed and the sum fits in
    /// a `u32`. Otherwise it is a lower bound saturated at `u32::MAX`.
    pub fn followed_by(self, next: Self) -> Self {
        match (self, next) {
            (Self::Fixed(first), Self::Fixed(second)) => match first.checked_add(second) {
                Some(total) => Self::Fixed(total),
                None => Self::AtLeast(u32::MAX),
            },
            (Self::Fixed(_), Self::AtLeast(_))
            | (Self::AtLeast(_), Self::Fixed(_) | Self::AtLeast(_)) => {
                Self::AtLeast(self.lower_bound().saturating_add(next.lower_bound()))
            },
        }
    }

    /// Returns a lower bound for the enum, even if it has a single variant.
    /// Adds one byte for the ULEB128 tag to the smallest variant body bound,
    /// saturating at `u32::MAX`. With no variants, the bound is one byte.
    pub fn enum_of_variants(variants: impl IntoIterator<Item = Self>) -> Self {
        let smallest_body = variants
            .into_iter()
            .map(Self::lower_bound)
            .min()
            .unwrap_or(0);
        Self::AtLeast(smallest_body.saturating_add(1))
    }
}

/// Layout description of a value.
pub struct ValueLayout {
    /// In-memory size in bytes.
    pub size: u32,
    /// In-memory alignment.
    pub align: u32,
    /// BCS size metadata. For Move VM V1 parity, the
    /// `constant_serialized_size` native returns `None` for vectors, enums,
    /// functions, and signers, including when nested inside structs.
    pub bcs_size: BcsSize,
    /// Flags with extra information about this layout / type.
    pub flags: LayoutFlags,
    /// Describes layout's shape.
    pub kind: LayoutKind,
    /// The type this layout describes.
    ///
    /// Set to [`None`] for
    /// - references and function values, which all share one layout and so
    ///   name no single type
    /// - enum variant bodies, which are not a type of their own
    //
    // TODO(perf): consider moving this into a side table indexed by
    // `LayoutId`, so the walks that never read it get a smaller `ValueLayout`.
    pub ty: Option<InternedType>,
}

impl fmt::Display for ValueLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            LayoutKind::Bool => write!(f, "bool"),
            LayoutKind::UnsignedInt => write!(f, "{}-byte unsigned integer", self.size),
            LayoutKind::SignedInt => write!(f, "{}-byte signed integer", self.size),
            LayoutKind::Address => write!(f, "address"),
            LayoutKind::Signer => write!(f, "signer"),
            LayoutKind::Struct { fields } => write!(f, "struct with {} fields", fields.len()),
            LayoutKind::Vector { .. } => write!(f, "vector"),
            LayoutKind::FrozenEnum { variants, .. } => {
                write!(f, "enum with {} variants", variants.len())
            },
            LayoutKind::Ref => write!(f, "reference"),
            LayoutKind::Function => write!(f, "function value"),
        }
    }
}

/// Layout information for a struct field.
pub struct FieldValueLayout {
    pub offset: u32,
    pub id: LayoutId,
    /// Declared field name.
    pub name: InternedIdentifier,
}

/// Struct fields and the pointer map [`ValueLayout::struct_layout`] derives from
/// their layouts at construction. Dereferences to the field list.
pub struct StructFields {
    fields: Box<[FieldValueLayout]>,
    pointers: PointerMap,
}

impl StructFields {
    /// Pointer slots relative to the start of the struct payload.
    #[inline(always)]
    pub fn pointers(&self) -> &PointerMap {
        &self.pointers
    }
}

impl Deref for StructFields {
    type Target = [FieldValueLayout];

    #[inline(always)]
    fn deref(&self) -> &[FieldValueLayout] {
        &self.fields
    }
}

/// Layout information for one variant of an enum.
pub struct VariantValueLayout {
    /// Declared variant name.
    pub name: InternedIdentifier,
    /// Layout of the variant's body, a [`LayoutKind::Struct`] over its fields.
    pub id: LayoutId,
}

/// Shape-specific layout data.
pub enum LayoutKind {
    /// A boolean: a 1-byte value holding `0` or `1`.
    Bool,
    /// An unsigned integer (`u8`, ..., `u256`).
    UnsignedInt,
    /// A signed integer (`i8`, ..., `i256`).
    SignedInt,
    /// An `address` (32 bytes).
    Address,
    /// A `signer` (32 bytes). Distinct from `Address` so it can be rejected on
    /// deserialization.
    Signer,
    /// An inline struct: fields laid out flat in the parent's payload. Structs
    /// nested in values are always inline. A resource's heap-object
    /// descriptor is not stored here: it is published per type during
    /// lowering.
    Struct {
        /// Field offsets, names, and layout IDs, with the derived payload pointer
        /// map.
        fields: StructFields,
    },
    /// A vector: an 8-byte heap-pointer slot. `elem_id` is the element layout
    /// (for the per-element walk); `descriptor_id` is the GC descriptor of the
    /// heap box (for stamping the header on deserialization).
    Vector {
        elem_id: LayoutId,
        descriptor_id: DescriptorId,
    },
    /// An enum whose variant layouts are fixed: an 8-byte heap-pointer slot
    /// pointing at an enum object. Each variant body has its own published
    /// layout, which may itself contain enums, vectors, or structs.
    ///
    /// TODO(completeness): revisit whether the variant set needs to be frozen.
    FrozenEnum {
        descriptor_id: DescriptorId,
        /// One entry per variant body, indexed by variant tag.
        variants: Box<[VariantValueLayout]>,
        /// Size of the enum object's data region: the 8-byte tag plus the
        /// widest variant body, rounded up to 8-byte alignment. Sized to the
        /// largest variant so any variant fits.
        max_size_across_variants: u32,
    },
    /// A reference (16-byte fat pointer). All references share this layout.
    Ref,
    /// A function/closure value (8-byte heap-pointer slot). All function
    /// values share this layout.
    Function,
}

impl ValueLayout {
    /// Builds a layout from its parts. The flag computation lives in the
    /// builder (it needs child layouts), so this is a plain constructor.
    pub fn new(
        ty: Option<InternedType>,
        size: u32,
        align: u32,
        bcs_size: BcsSize,
        flags: LayoutFlags,
        kind: LayoutKind,
    ) -> Self {
        debug_assert!(
            align <= MAX_ALIGN as u32,
            "value alignment must not exceed MAX_ALIGN"
        );
        Self {
            size,
            align,
            bcs_size,
            flags,
            kind,
            ty,
        }
    }

    /// Returns true if a value of this layout has no padding and no pointers.
    pub fn has_no_pointers_no_padding(&self) -> bool {
        self.flags.contains(LayoutFlags::NO_POINTERS_NO_PADDING)
    }

    /// Returns true if every byte pattern of this value's in-memory size is a
    /// valid value, so deserialization can copy the BCS bytes in one `memcpy`
    /// without per-byte validation. False for anything that reaches a `bool`
    /// or `signer`.
    pub fn all_byte_patterns_valid(&self) -> bool {
        self.flags.contains(LayoutFlags::ALL_BYTE_PATTERNS_VALID)
    }

    /// Returns the exact BCS byte count when the layout records one.
    pub fn fixed_serialized_size(&self) -> Option<u32> {
        self.bcs_size.fixed()
    }

    /// Returns a lower bound on the BCS byte count of any value of this type.
    pub fn min_serialized_size(&self) -> u32 {
        self.bcs_size.lower_bound()
    }

    /// Layout of `bool`: a 1-byte `0`/`1` value.
    pub fn bool() -> Self {
        Self {
            size: 1,
            align: 1,
            bcs_size: BcsSize::Fixed(1),
            flags: LayoutFlags::NO_POINTERS_NO_PADDING,
            kind: LayoutKind::Bool,
            ty: Some(BOOL_TY),
        }
    }

    /// Layout of `u8`.
    pub fn u8() -> Self {
        Self::unsigned_int(U8_TY)
    }

    /// Layout of `u16`.
    pub fn u16() -> Self {
        Self::unsigned_int(U16_TY)
    }

    /// Layout of `u32`.
    pub fn u32() -> Self {
        Self::unsigned_int(U32_TY)
    }

    /// Layout of `u64`.
    pub fn u64() -> Self {
        Self::unsigned_int(U64_TY)
    }

    /// Layout of `u128`.
    pub fn u128() -> Self {
        Self::unsigned_int(U128_TY)
    }

    /// Layout of `u256`.
    pub fn u256() -> Self {
        Self::unsigned_int(U256_TY)
    }

    /// Layout of `i8`.
    pub fn i8() -> Self {
        Self::signed_int(I8_TY)
    }

    /// Layout of `i16`.
    pub fn i16() -> Self {
        Self::signed_int(I16_TY)
    }

    /// Layout of `i32`.
    pub fn i32() -> Self {
        Self::signed_int(I32_TY)
    }

    /// Layout of `i64`.
    pub fn i64() -> Self {
        Self::signed_int(I64_TY)
    }

    /// Layout of `i128`.
    pub fn i128() -> Self {
        Self::signed_int(I128_TY)
    }

    /// Layout of `i256`.
    pub fn i256() -> Self {
        Self::signed_int(I256_TY)
    }

    /// Layout of `address`.
    pub fn address() -> Self {
        Self {
            size: 32,
            align: MAX_ALIGN as u32,
            bcs_size: BcsSize::Fixed(32),
            flags: LayoutFlags::NO_POINTERS_NO_PADDING | LayoutFlags::ALL_BYTE_PATTERNS_VALID,
            kind: LayoutKind::Address,
            ty: Some(ADDRESS_TY),
        }
    }

    /// Layout of `signer`: the address shape, but never deserializable.
    pub fn signer() -> Self {
        Self {
            size: 32,
            align: MAX_ALIGN as u32,
            // TODO(correctness): not `Fixed` for V1 parity: V1's
            // `bcs::constant_serialized_size` returns `none` for `signer`, which has two
            // encodings there. MonoMove's is always 32 bytes, so revisit if V1 fixes it.
            bcs_size: BcsSize::AtLeast(32),
            // No `ALL_BYTE_PATTERNS_VALID`: without it deserialization takes the
            // per-byte path, which rejects `signer` instead of copying the bytes.
            flags: LayoutFlags::NO_POINTERS_NO_PADDING,
            kind: LayoutKind::Signer,
            ty: Some(SIGNER_TY),
        }
    }

    /// Layout shared by all reference types (16-byte fat pointer).
    pub fn reference() -> Self {
        Self {
            size: 16,
            align: MAX_ALIGN as u32,
            // References have no BCS encoding.
            bcs_size: BcsSize::AtLeast(0),
            flags: LayoutFlags::empty(),
            kind: LayoutKind::Ref,
            ty: None,
        }
    }

    /// Layout shared by all function values (heap-pointer slot).
    pub fn function() -> Self {
        /// The shortest decodable closure has empty module and function names,
        /// no type arguments, and no captures. Its header contains the sequence
        /// length (1 byte), version (2), module address (32), the lengths of
        /// both names and the type argument list (1 each), and capture mask (8).
        /// The runtime test `deserialize_vector_of_smallest_closure` builds this
        /// closure and checks its length, so a wrong value fails it.
        const MIN_BCS_SIZE: u32 = 1 + 2 + 32 + 1 + 1 + 1 + 8;
        Self {
            size: 8,
            align: MAX_ALIGN as u32,
            bcs_size: BcsSize::AtLeast(MIN_BCS_SIZE),
            flags: LayoutFlags::empty(),
            kind: LayoutKind::Function,
            ty: None,
        }
    }

    /// Layout for vectors (heap pointer slot).
    pub fn vector(ty: InternedType, elem_id: LayoutId, descriptor_id: DescriptorId) -> Self {
        Self {
            size: 8,
            align: MAX_ALIGN as u32,
            // An empty vector encodes to a one-byte length prefix.
            bcs_size: BcsSize::AtLeast(1),
            // Vectors are heap pointers, so their data can be bulk copied or
            // compared only if its element has no pointers or no padding, but
            // otherwise vectors do not qualify.
            flags: LayoutFlags::empty(),
            kind: LayoutKind::Vector {
                elem_id,
                descriptor_id,
            },
            ty: Some(ty),
        }
    }

    /// Builds the layout and pointer map for a struct or an enum variant body. Each
    /// field's layout ID must resolve in `layouts`.
    ///
    /// Fields must appear in offset order, fit within `size`, and occupy disjoint
    /// ranges. Pointer-bearing fields require 8-byte alignment. A zero-sized field
    /// may share its offset with the next field.
    pub fn struct_layout<L: LayoutProvider + ?Sized>(
        layouts: &L,
        ty: Option<InternedType>,
        size: u32,
        align: u32,
        bcs_size: BcsSize,
        flags: LayoutFlags,
        fields: Box<[FieldValueLayout]>,
    ) -> Result<ValueLayout, PointerMapError> {
        debug_assert!(
            align <= MAX_ALIGN as u32,
            "value alignment must not exceed MAX_ALIGN"
        );
        let mut builder = PointerMapBuilder::new(layouts);
        for field in fields.iter() {
            builder.push_value(field.offset, field.id)?;
        }
        let fields = StructFields {
            fields,
            pointers: builder.finish_within(size)?,
        };
        Ok(Self {
            size,
            align,
            bcs_size,
            flags,
            kind: LayoutKind::Struct { fields },
            ty,
        })
    }

    /// Layout for a frozen enum. Compute `bcs_size` from the variant body
    /// sizes with [`BcsSize::enum_of_variants`].
    pub fn frozen_enum(
        ty: InternedType,
        descriptor_id: DescriptorId,
        variants: Box<[VariantValueLayout]>,
        max_size_across_variants: u32,
        bcs_size: BcsSize,
    ) -> ValueLayout {
        Self {
            size: 8,
            align: MAX_ALIGN as u32,
            bcs_size,
            flags: LayoutFlags::empty(),
            kind: LayoutKind::FrozenEnum {
                descriptor_id,
                variants,
                max_size_across_variants,
            },
            ty: Some(ty),
        }
    }

    fn unsigned_int(ty: InternedType) -> Self {
        Self::int(ty, LayoutKind::UnsignedInt)
    }

    fn signed_int(ty: InternedType) -> Self {
        Self::int(ty, LayoutKind::SignedInt)
    }

    /// Layout for an integer type, whose size and alignment follow from it.
    fn int(ty: InternedType, kind: LayoutKind) -> Self {
        let (size, align) = intrinsic_slot_size_and_align(view_type(ty))
            .expect("an integer type has an intrinsic size and alignment");
        Self {
            size,
            align,
            bcs_size: BcsSize::Fixed(size),
            flags: LayoutFlags::NO_POINTERS_NO_PADDING | LayoutFlags::ALL_BYTE_PATTERNS_VALID,
            kind,
            ty: Some(ty),
        }
    }
}

// Reserved layout IDs for types whose layout does not depend on type
// arguments (primitives, references, functions). They occupy the first slots
// of every layout table, in exactly this order.
//
// # Invariants
//
// - The numeric IDs below must match the order of [`reserved_layouts`], which
//   seeds the table. Keep the two in sync.
// - Never reorder or renumber an existing entry, and never insert in the
//   middle: a layout table built at an earlier version would then resolve old
//   IDs to the wrong layout. Only append new reserved IDs at the end.

/// Reserved layout ID for [`Type::Bool`].
pub const BOOL_LAYOUT_ID: LayoutId = LayoutId(0);

/// Reserved layout ID for [`Type::U8`].
pub const U8_LAYOUT_ID: LayoutId = LayoutId(1);

/// Reserved layout ID for [`Type::U16`].
pub const U16_LAYOUT_ID: LayoutId = LayoutId(2);

/// Reserved layout ID for [`Type::U32`].
pub const U32_LAYOUT_ID: LayoutId = LayoutId(3);

/// Reserved layout ID for [`Type::U64`].
pub const U64_LAYOUT_ID: LayoutId = LayoutId(4);

/// Reserved layout ID for [`Type::U128`].
pub const U128_LAYOUT_ID: LayoutId = LayoutId(5);

/// Reserved layout ID for [`Type::U256`].
pub const U256_LAYOUT_ID: LayoutId = LayoutId(6);

/// Reserved layout ID for [`Type::I8`].
pub const I8_LAYOUT_ID: LayoutId = LayoutId(7);

/// Reserved layout ID for [`Type::I16`].
pub const I16_LAYOUT_ID: LayoutId = LayoutId(8);

/// Reserved layout ID for [`Type::I32`].
pub const I32_LAYOUT_ID: LayoutId = LayoutId(9);

/// Reserved layout ID for [`Type::I64`].
pub const I64_LAYOUT_ID: LayoutId = LayoutId(10);

/// Reserved layout ID for [`Type::I128`].
pub const I128_LAYOUT_ID: LayoutId = LayoutId(11);

/// Reserved layout ID for [`Type::I256`].
pub const I256_LAYOUT_ID: LayoutId = LayoutId(12);

/// Reserved layout ID for [`Type::Address`].
pub const ADDRESS_LAYOUT_ID: LayoutId = LayoutId(13);

/// Reserved layout ID shared by all reference types.
pub const REF_LAYOUT_ID: LayoutId = LayoutId(14);

/// Reserved layout ID shared by all function values.
pub const FUNCTION_LAYOUT_ID: LayoutId = LayoutId(15);

/// Reserved layout ID for [`Type::Signer`].
pub const SIGNER_LAYOUT_ID: LayoutId = LayoutId(16);

/// Returns the reserved [`LayoutId`] for a type whose layout is arg-independent
/// (primitives, references, functions), or [`None`] for types that must be
/// built and looked up in the table (vectors, nominals) or are unsized (type
/// parameters).
pub fn reserved_layout_id(ty: &Type) -> Option<LayoutId> {
    Some(match ty {
        Type::Bool => BOOL_LAYOUT_ID,
        Type::U8 => U8_LAYOUT_ID,
        Type::U16 => U16_LAYOUT_ID,
        Type::U32 => U32_LAYOUT_ID,
        Type::U64 => U64_LAYOUT_ID,
        Type::U128 => U128_LAYOUT_ID,
        Type::U256 => U256_LAYOUT_ID,
        Type::I8 => I8_LAYOUT_ID,
        Type::I16 => I16_LAYOUT_ID,
        Type::I32 => I32_LAYOUT_ID,
        Type::I64 => I64_LAYOUT_ID,
        Type::I128 => I128_LAYOUT_ID,
        Type::I256 => I256_LAYOUT_ID,
        Type::Address => ADDRESS_LAYOUT_ID,
        Type::Signer => SIGNER_LAYOUT_ID,
        Type::ImmutRef { .. } | Type::MutRef { .. } => REF_LAYOUT_ID,
        Type::Function { .. } => FUNCTION_LAYOUT_ID,
        Type::Vector { .. } | Type::Nominal { .. } | Type::TypeParam { .. } => return None,
    })
}

/// Returns the initial layout table: the reserved entries in ID order.
pub fn reserved_layouts() -> Vec<ValueLayout> {
    // Order MUST match the `*_LAYOUT_ID` constants above.
    vec![
        ValueLayout::bool(),
        ValueLayout::u8(),
        ValueLayout::u16(),
        ValueLayout::u32(),
        ValueLayout::u64(),
        ValueLayout::u128(),
        ValueLayout::u256(),
        ValueLayout::i8(),
        ValueLayout::i16(),
        ValueLayout::i32(),
        ValueLayout::i64(),
        ValueLayout::i128(),
        ValueLayout::i256(),
        ValueLayout::address(),
        ValueLayout::reference(),
        ValueLayout::function(),
        ValueLayout::signer(),
    ]
}

/// Per-ID and per-type lookup of [`ValueLayout`]s.
pub trait LayoutProvider {
    /// Returns the layout for `id`, or [`None`] if `id` is unknown.
    fn layout(&self, id: LayoutId) -> Option<&ValueLayout>;

    /// Returns the layout id for `ty`, or [`None`] if no layout has been
    /// published for it yet (e.g. its module is not loaded).
    fn layout_id(&self, ty: InternedType) -> Option<LayoutId>;

    /// Returns the interner these layouts were built against, or [`None`] for a
    /// provider that has none. Deserializing a function value interns the
    /// target's identity, so a provider without an interner cannot decode one.
    fn interner(&self) -> Option<&dyn Interner> {
        None
    }

    fn layout_by_ty(&self, ty: InternedType) -> Option<&ValueLayout> {
        let id = self.layout_id(ty)?;
        self.layout(id)
    }

    /// In-memory size and alignment of a value of type `ty`. Intrinsic shapes
    /// (primitives, references, vectors, functions) resolve without the table;
    /// nominal types resolve through their published [`ValueLayout`]. Returns
    /// [`None`] for unresolved type parameters and for nominals whose layout
    /// has not been published yet. A type is *sized* when this returns `Some`.
    fn size_and_align(&self, ty: InternedType) -> Option<(Size, Alignment)> {
        intrinsic_slot_size_and_align(view_type(ty))
            .or_else(|| self.layout_by_ty(ty).map(|l| (l.size, l.align)))
    }
}

/// In-memory layout table used by unit tests as a lightweight
/// [`LayoutProvider`].
pub struct ValueLayoutTable {
    table: Vec<ValueLayout>,
    by_ty: UnorderedMap<InternedType, LayoutId>,
}

impl ValueLayoutTable {
    pub fn new() -> Self {
        Self {
            table: reserved_layouts(),
            by_ty: UnorderedMap::new(),
        }
    }

    /// Publishes `layout` for the type it was built for.
    pub fn push(&mut self, layout: ValueLayout) -> LayoutId {
        let ty = layout.ty.expect("a published layout carries its type");
        let id = self.push_anonymous(layout);
        self.by_ty.insert(ty, id);
        id
    }

    /// Publishes a layout that is not a type's own, such as an enum variant
    /// body.
    pub fn push_anonymous(&mut self, layout: ValueLayout) -> LayoutId {
        let id = LayoutId::from_usize(self.table.len());
        self.table.push(layout);
        id
    }
}

impl Default for ValueLayoutTable {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutProvider for ValueLayoutTable {
    fn layout(&self, id: LayoutId) -> Option<&ValueLayout> {
        self.table.get(id.as_usize())
    }

    fn layout_id(&self, ty: InternedType) -> Option<LayoutId> {
        if let Some(id) = reserved_layout_id(view_type(ty)) {
            return Some(id);
        }
        self.by_ty.get(&ty).copied()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use mono_move_alloc::GlobalArenaPtr;

    /// A struct layout of `size` bytes with one field per `(offset, id)`,
    /// resolving the fields through `layouts`.
    pub(crate) fn struct_layout<L: LayoutProvider + ?Sized>(
        layouts: &L,
        size: u32,
        fields: &[(u32, LayoutId)],
    ) -> Result<ValueLayout, PointerMapError> {
        let fields = fields
            .iter()
            .map(|&(offset, id)| FieldValueLayout {
                offset,
                id,
                name: GlobalArenaPtr::from_static("f"),
            })
            .collect::<Box<[_]>>();
        ValueLayout::struct_layout(
            layouts,
            None,
            size,
            8,
            BcsSize::AtLeast(0),
            LayoutFlags::empty(),
            fields,
        )
    }

    #[test]
    fn struct_layout_rejects_overlapping_fields() {
        let table = ValueLayoutTable::new();
        // Pointer fields in descending order.
        assert_eq!(
            struct_layout(&table, 16, &[
                (8, FUNCTION_LAYOUT_ID),
                (0, FUNCTION_LAYOUT_ID)
            ])
            .err(),
            Some(PointerMapError::OutOfOrder { offset: 0, end: 16 })
        );
        // A scalar and a pointer at the same offset, in either order.
        assert_eq!(
            struct_layout(&table, 16, &[(0, U64_LAYOUT_ID), (0, FUNCTION_LAYOUT_ID)]).err(),
            Some(PointerMapError::OutOfOrder { offset: 0, end: 8 })
        );
        assert_eq!(
            struct_layout(&table, 16, &[(0, FUNCTION_LAYOUT_ID), (0, U64_LAYOUT_ID)]).err(),
            Some(PointerMapError::OutOfOrder { offset: 0, end: 8 })
        );
        // Scalars in descending order, and a scalar starting inside the one
        // before it.
        assert_eq!(
            struct_layout(&table, 16, &[(8, U64_LAYOUT_ID), (0, U64_LAYOUT_ID)]).err(),
            Some(PointerMapError::OutOfOrder { offset: 0, end: 16 })
        );
        assert_eq!(
            struct_layout(&table, 16, &[(0, U64_LAYOUT_ID), (4, U32_LAYOUT_ID)]).err(),
            Some(PointerMapError::OutOfOrder { offset: 4, end: 8 })
        );
        // Adjacent fields are accepted.
        let layout =
            struct_layout(&table, 16, &[(0, U64_LAYOUT_ID), (8, FUNCTION_LAYOUT_ID)]).unwrap();
        let LayoutKind::Struct { fields } = &layout.kind else {
            panic!("expected a struct layout");
        };
        assert_eq!(fields.len(), 2);
        assert_eq!(fields.pointers().slots(), [8]);
    }

    #[test]
    fn struct_layout_rejects_a_field_past_the_end() {
        let table = ValueLayoutTable::new();
        // A scalar ending past the struct, and a pointer starting at its end.
        assert_eq!(
            struct_layout(&table, 12, &[(0, U32_LAYOUT_ID), (8, U64_LAYOUT_ID)]).err(),
            Some(PointerMapError::OutsideRegion {
                end: 16,
                region_size: 12
            })
        );
        assert_eq!(
            struct_layout(&table, 8, &[(8, FUNCTION_LAYOUT_ID)]).err(),
            Some(PointerMapError::OutsideRegion {
                end: 16,
                region_size: 8
            })
        );
        assert_eq!(
            struct_layout(&table, u32::MAX, &[(u32::MAX - 3, U64_LAYOUT_ID)]).err(),
            Some(PointerMapError::OffsetOverflow {
                offset: u32::MAX - 3,
                extent: 8
            })
        );
        // A field ending exactly at the end is accepted.
        assert!(struct_layout(&table, 16, &[(8, U64_LAYOUT_ID)]).is_ok());
    }

    #[test]
    fn struct_layout_accepts_zero_sized_fields() {
        let table = ValueLayoutTable::new();
        let empty = ValueLayout::struct_layout(
            &table,
            None,
            0,
            1,
            BcsSize::AtLeast(0),
            LayoutFlags::empty(),
            Box::new([]),
        )
        .unwrap();
        let mut table = ValueLayoutTable::new();
        let empty = table.push_anonymous(empty);
        assert!(struct_layout(&table, 8, &[
            (0, empty),
            (0, U64_LAYOUT_ID),
            (8, empty),
            (8, empty)
        ])
        .is_ok());
    }

    #[test]
    fn reserved_layouts_match_ids() {
        let layouts = reserved_layouts();
        assert_eq!(layouts.len(), 17);

        let cases = [
            (BOOL_LAYOUT_ID, 1),
            (U8_LAYOUT_ID, 1),
            (U16_LAYOUT_ID, 2),
            (U32_LAYOUT_ID, 4),
            (U64_LAYOUT_ID, 8),
            (U128_LAYOUT_ID, 16),
            (U256_LAYOUT_ID, 32),
            (I8_LAYOUT_ID, 1),
            (I256_LAYOUT_ID, 32),
            (ADDRESS_LAYOUT_ID, 32),
        ];
        for (id, width) in cases {
            let l = &layouts[id.as_usize()];
            assert_eq!(l.size, width);
            assert_eq!(l.bcs_size, BcsSize::Fixed(width));
            assert!(l.has_no_pointers_no_padding());
        }

        assert!(matches!(
            layouts[U64_LAYOUT_ID.as_usize()].kind,
            LayoutKind::UnsignedInt
        ));
        assert!(matches!(
            layouts[I8_LAYOUT_ID.as_usize()].kind,
            LayoutKind::SignedInt
        ));
        assert!(matches!(
            layouts[ADDRESS_LAYOUT_ID.as_usize()].kind,
            LayoutKind::Address
        ));

        let r = &layouts[REF_LAYOUT_ID.as_usize()];
        assert_eq!(r.size, 16);
        assert_eq!(r.bcs_size, BcsSize::AtLeast(0));
        assert!(matches!(r.kind, LayoutKind::Ref));

        let f = &layouts[FUNCTION_LAYOUT_ID.as_usize()];
        assert_eq!(f.size, 8);
        assert_eq!(f.bcs_size, BcsSize::AtLeast(46));
        assert!(matches!(f.kind, LayoutKind::Function));

        let s = &layouts[SIGNER_LAYOUT_ID.as_usize()];
        assert_eq!(s.size, 32);
        assert_eq!(s.bcs_size, BcsSize::AtLeast(32));
        assert!(s.has_no_pointers_no_padding());
        assert!(!s.all_byte_patterns_valid());
        assert!(matches!(s.kind, LayoutKind::Signer));
    }

    #[test]
    fn bcs_size_followed_by() {
        use BcsSize::{AtLeast, Fixed};
        assert_eq!(Fixed(8).followed_by(Fixed(32)), Fixed(40));
        assert_eq!(Fixed(8).followed_by(AtLeast(1)), AtLeast(9));
        assert_eq!(AtLeast(1).followed_by(Fixed(8)), AtLeast(9));
        assert_eq!(AtLeast(1).followed_by(AtLeast(32)), AtLeast(33));
        assert_eq!(Fixed(u32::MAX).followed_by(Fixed(1)), AtLeast(u32::MAX));
        assert_eq!(AtLeast(u32::MAX).followed_by(Fixed(1)), AtLeast(u32::MAX));
    }

    #[test]
    fn bcs_size_enum_of_variants() {
        use BcsSize::{AtLeast, Fixed};
        assert_eq!(BcsSize::enum_of_variants([Fixed(0), Fixed(8)]), AtLeast(1));
        assert_eq!(BcsSize::enum_of_variants([Fixed(8), Fixed(0)]), AtLeast(1));
        assert_eq!(
            BcsSize::enum_of_variants([Fixed(8), AtLeast(9)]),
            AtLeast(9)
        );
        assert_eq!(BcsSize::enum_of_variants([Fixed(8)]), AtLeast(9));
        assert_eq!(
            BcsSize::enum_of_variants([AtLeast(u32::MAX)]),
            AtLeast(u32::MAX)
        );
        assert_eq!(BcsSize::enum_of_variants([]), AtLeast(1));
    }

    #[test]
    fn reserved_layout_id_maps_primitives_and_pointers() {
        assert_eq!(reserved_layout_id(&Type::U64), Some(U64_LAYOUT_ID));
        assert_eq!(reserved_layout_id(&Type::Address), Some(ADDRESS_LAYOUT_ID));
        assert_eq!(reserved_layout_id(&Type::Signer), Some(SIGNER_LAYOUT_ID));
        assert_eq!(
            reserved_layout_id(&Type::ImmutRef {
                inner: crate::types::U64_TY
            }),
            Some(REF_LAYOUT_ID)
        );
        assert_eq!(
            reserved_layout_id(&Type::Vector {
                elem: crate::types::U64_TY
            }),
            None
        );
        assert_eq!(reserved_layout_id(&Type::TypeParam { idx: 0 }), None);
    }
}
