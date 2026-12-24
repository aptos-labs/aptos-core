// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A pointer map locates 8-byte pointer slots in a memory region. It stores slot
//! offsets directly or refers to inline structs by offset and layout.
//!
//! ```text
//! struct S0 { a: vector<u8>, b: vector<u8> }   // slots [0, 8]
//! struct S1 { a: S0, b: S0 }                   // slots [0, 8, 16, 24]
//! struct S2 { a: S1, b: S1 }                   // nested [S1 at 0, S1 at 32]
//! ```
//!
//! Each `S0` contributes two 4-byte offsets to `S1`. Each `S1` contributes one
//! 8-byte layout reference to `S2`. Choosing the smaller representation bounds
//! entry storage at 8 bytes per field at any nesting depth.

use crate::{
    types::{intrinsic_slot_size_and_align, view_type, InternedType, Type},
    value_layout::{LayoutId, LayoutKind, LayoutProvider, StructFields, ValueLayout},
};
use shared_dsa::UnorderedSet;
use std::fmt;
use thiserror::Error;

/// Pointer slots in a region, represented by byte offsets and nested struct
/// layouts.
///
/// [`PointerMapBuilder`] and [`Self::from_slots`] maintain these invariants.
///
/// - All offsets are 8-byte aligned.
/// - Direct slots and nested values are each sorted by offset.
/// - Entries are disjoint. Slots span 8 bytes. Nested entries span the full struct.
/// - Every nested struct's map has more than 8 bytes of entries.
/// - `end` is the exclusive end of the last entry, or zero for an empty map.
///
/// [`Self::check`] verifies these properties against a layout table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct PointerMap {
    /// Offsets of 8-byte pointer slots.
    slots: Box<[u32]>,
    /// Inline structs traced through their layout's pointer map.
    nested: Box<[NestedValue]>,
    /// Exclusive end of the last entry, or zero for an empty map.
    end: u32,
}

/// An inline struct traced through its layout's pointer map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NestedValue {
    /// Offset of the value within the region.
    pub offset: u32,
    /// The struct's [`LayoutKind::Struct`] layout.
    pub layout: LayoutId,
}

/// One entry of a [`PointerMap`], as [`PointerMap::entries`] yields them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapEntry {
    /// An 8-byte pointer slot at this offset.
    Slot(u32),
    /// An inline struct value traced through its layout's map.
    Nested(NestedValue),
}

impl PointerMap {
    /// The map of a region without pointers. Does not allocate.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The map of a region holding only one value of layout `id`, with offsets
    /// relative to the start of the value: a vector gives `[0]`, and
    /// `struct S { a: u64, v: vector<u8> }` gives `[8]`. A struct gives its own
    /// map, not a nested entry naming itself, which saves readers one lookup.
    pub fn of_value<L: LayoutProvider + ?Sized>(
        layouts: &L,
        id: LayoutId,
    ) -> Result<Self, PointerMapError> {
        let layout = layouts
            .layout(id)
            .ok_or(PointerMapError::UnknownLayout(id))?;
        if let LayoutKind::Struct { fields } = &layout.kind {
            return Ok(fields.pointers().clone());
        }
        let mut builder = PointerMapBuilder::new(layouts);
        builder.push_layout(0, id, layout)?;
        Ok(builder.finish())
    }

    /// Same as [`Self::of_value`], for the value of type `ty`.
    pub fn of_type<L: LayoutProvider + ?Sized>(
        layouts: &L,
        ty: InternedType,
    ) -> Result<Self, PointerMapError> {
        if let Type::Nominal { .. } = view_type(ty) {
            let id = layouts
                .layout_id(ty)
                .ok_or(PointerMapError::TypeWithoutLayout)?;
            return Self::of_value(layouts, id);
        }
        let mut builder = PointerMapBuilder::new(layouts);
        builder.push_type(0, ty)?;
        Ok(builder.finish())
    }

    /// Builds a flat map from strictly increasing, 8-byte-aligned offsets. The
    /// exclusive end of every slot must fit in `u32`.
    pub fn from_slots(slots: Vec<u32>) -> Result<Self, PointerMapError> {
        let mut end = 0;
        for &offset in &slots {
            check_start(offset, end)?;
            check_aligned(offset)?;
            end = checked_end(offset, SLOT_SIZE)?;
        }
        Ok(Self {
            slots: slots.into_boxed_slice(),
            nested: Box::default(),
            end,
        })
    }

    /// Offsets of the 8-byte pointer slots, ascending.
    pub fn slots(&self) -> &[u32] {
        &self.slots
    }

    /// Inline struct values traced through their own layout's map, ascending
    /// by offset.
    pub fn nested(&self) -> &[NestedValue] {
        &self.nested
    }

    /// The slots and nested values merged in ascending offset order, a slot
    /// before a nested value at the same offset. Does not allocate.
    pub fn entries(&self) -> impl Iterator<Item = MapEntry> + '_ {
        let mut slots = self.slots.iter().copied().peekable();
        let mut nested = self.nested.iter().copied().peekable();
        std::iter::from_fn(move || {
            let take_slot = match (slots.peek(), nested.peek()) {
                (None, None) => return None,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (Some(&slot), Some(value)) => slot <= value.offset,
            };
            if take_slot {
                slots.next().map(MapEntry::Slot)
            } else {
                nested.next().map(MapEntry::Nested)
            }
        })
    }

    /// Exclusive end of the last entry, or zero for an empty map. A nested entry
    /// covers the full size of its struct.
    pub fn end(&self) -> u32 {
        self.end
    }

    /// Whether the region holds no pointers.
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty() && self.nested.is_empty()
    }

    /// Calls `visit` with `base + offset` for each pointer slot. Each map's direct
    /// slots are visited in ascending order before its nested structs, which are
    /// traversed depth first in offset order.
    ///
    /// `base` plus every slot or nested value offset reached during traversal must
    /// fit in `usize`. Flat maps leave `pending` untouched. Nested traversal
    /// restores its original length on success and on error.
    ///
    /// Stops at the first visitor error or missing or non-struct nested layout.
    #[inline(always)]
    pub fn for_each_slot<L, E>(
        &self,
        layouts: &L,
        base: usize,
        pending: &mut Vec<(usize, LayoutId)>,
        mut visit: impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E>
    where
        L: LayoutProvider + ?Sized,
        E: From<PointerMapError>,
    {
        for &slot in self.slots.iter() {
            visit(base + slot as usize)?;
        }
        if self.nested.is_empty() {
            return Ok(());
        }
        let floor = pending.len();
        let result = self.visit_nested(layouts, base, pending, floor, &mut visit);
        pending.truncate(floor);
        result
    }

    /// Appends all pointer-slot offsets in [`Self::for_each_slot`] order, using
    /// `pending` as its work list. Propagates traversal errors and returns
    /// [`PointerMapError::TracedOffsetTooLarge`] if an offset exceeds `u32`.
    /// Offsets appended before an error remain in `offsets`.
    pub fn flatten_into<L: LayoutProvider + ?Sized>(
        &self,
        layouts: &L,
        pending: &mut Vec<(usize, LayoutId)>,
        offsets: &mut Vec<u32>,
    ) -> Result<(), PointerMapError> {
        self.for_each_slot(layouts, 0, pending, |offset| {
            let offset = u32::try_from(offset)
                .map_err(|_| PointerMapError::TracedOffsetTooLarge { offset })?;
            offsets.push(offset);
            Ok(())
        })
    }

    /// Checks this map's entry invariants and bounds against `region_size`. A
    /// standalone map has no field list to compare against.
    ///
    /// For each nested struct, [`Self::check_struct_layout`] describes the
    /// additional checks against its fields and size. Verification follows both
    /// struct fields and nested map entries independently of [`PointerMapBuilder`].
    ///
    /// Reuse `checked` across maps from the same layout table to skip previously
    /// verified layouts. New layouts remain in the set only if the entire check
    /// succeeds.
    pub fn check<L: LayoutProvider + ?Sized>(
        &self,
        layouts: &L,
        region_size: u32,
        checked: &mut UnorderedSet<LayoutId>,
    ) -> Result<(), PointerMapError> {
        self.check_entries(layouts, region_size)?;
        let work = self
            .nested
            .iter()
            .map(|value| value.layout)
            .filter(|id| !checked.contains(id))
            .collect::<Vec<_>>();
        if work.is_empty() {
            return Ok(());
        }
        check_layouts(layouts, work, checked)
    }

    /// Checks the struct map against the layout size and the entries implied by its
    /// fields. Scalars contribute no slots. References, vectors, enums, and
    /// functions contribute one slot. A struct field contributes its map entries
    /// shifted by the field offset if they fit in 8 bytes, or one nested entry
    /// otherwise.
    ///
    /// The check follows inline struct fields and nested map entries. Enum payloads
    /// and vector elements belong to separate objects. `checked` has the same reuse
    /// and rollback rules as in [`Self::check`].
    pub fn check_struct_layout<L: LayoutProvider + ?Sized>(
        layouts: &L,
        id: LayoutId,
        checked: &mut UnorderedSet<LayoutId>,
    ) -> Result<(), PointerMapError> {
        if checked.contains(&id) {
            return Ok(());
        }
        check_layouts(layouts, vec![id], checked)
    }

    /// Walks nested values using only the portion of `pending` above `floor`.
    /// Keeping this loop out of line limits the code inlined for flat maps.
    #[inline(never)]
    fn visit_nested<L, E>(
        &self,
        layouts: &L,
        base: usize,
        pending: &mut Vec<(usize, LayoutId)>,
        floor: usize,
        visit: &mut impl FnMut(usize) -> Result<(), E>,
    ) -> Result<(), E>
    where
        L: LayoutProvider + ?Sized,
        E: From<PointerMapError>,
    {
        push_pending(pending, base, &self.nested);
        while pending.len() > floor {
            let Some((value_base, id)) = pending.pop() else {
                break;
            };
            let (_, map) = struct_layout_map(layouts, id)?;
            for &slot in map.slots.iter() {
                visit(value_base + slot as usize)?;
            }
            push_pending(pending, value_base, &map.nested);
        }
        Ok(())
    }

    /// Checks entry alignment, ordering, disjointness, nested layout kind and map
    /// size, region bounds, and the cached end offset.
    fn check_entries<L: LayoutProvider + ?Sized>(
        &self,
        layouts: &L,
        region_size: u32,
    ) -> Result<(), PointerMapError> {
        // Checking consecutive entries in the merged sequence also checks ordering
        // within each list.
        let mut previous_end = 0u32;
        for entry in self.entries() {
            let (offset, extent) = match entry {
                MapEntry::Slot(offset) => (offset, SLOT_SIZE),
                MapEntry::Nested(value) => {
                    let (size, map) = struct_layout_map(layouts, value.layout)?;
                    let map_size = map.size();
                    if map_size <= REFERENCE_SIZE {
                        return Err(PointerMapError::NestedMapTooSmall {
                            layout: value.layout,
                            size: map_size,
                        });
                    }
                    (value.offset, size)
                },
            };
            if !offset.is_multiple_of(SLOT_SIZE) {
                return Err(PointerMapError::Misaligned { offset });
            }
            if offset < previous_end {
                return Err(PointerMapError::OutOfOrder {
                    offset,
                    end: previous_end,
                });
            }
            let end = offset
                .checked_add(extent)
                .ok_or(PointerMapError::OffsetOverflow { offset, extent })?;
            if end > region_size {
                return Err(PointerMapError::OutsideRegion { end, region_size });
            }
            previous_end = end;
        }
        if previous_end != self.end {
            return Err(PointerMapError::WrongEnd {
                stored: self.end,
                derived: previous_end,
            });
        }
        Ok(())
    }

    /// Storage used by the entries for the inlining decision, at 4 bytes per slot
    /// and 8 bytes per nested value.
    fn size(&self) -> usize {
        SLOT_ENTRY_SIZE * self.slots.len() + REFERENCE_SIZE * self.nested.len()
    }
}

/// Builds a [`PointerMap`] from the values of a region, pushed in ascending
/// offset order without overlaps. A zero-sized value may share its offset with
/// the next value. The only way to make a map with nested values.
///
/// A value contributes by its layout:
///
/// | value at `offset`                      | contribution               |
/// |----------------------------------------|----------------------------|
/// | integer, `bool`, `address`, `signer`   | nothing                    |
/// | reference, vector, enum, function      | a slot at `offset`         |
/// | struct whose map is empty              | nothing                    |
/// | struct whose map is at most 8 bytes    | its entries, shifted       |
/// | any other struct                       | a nested value at `offset` |
///
/// Each direct offset costs 4 bytes and each nested entry costs 8. Inlining up to
/// two offsets or one nested entry costs at most as much as a reference to the
/// struct.
pub struct PointerMapBuilder<'a, L: LayoutProvider + ?Sized> {
    layouts: &'a L,
    slots: Vec<u32>,
    nested: Vec<NestedValue>,
    /// One past the last byte an entry covers.
    end: u32,
    /// One past the last byte of the last value pushed.
    values_end: u32,
}

impl<'a, L: LayoutProvider + ?Sized> PointerMapBuilder<'a, L> {
    /// An empty builder resolving layouts through `layouts`.
    pub fn new(layouts: &'a L) -> Self {
        Self {
            layouts,
            slots: Vec::new(),
            nested: Vec::new(),
            end: 0,
            values_end: 0,
        }
    }

    /// Adds the value of layout `id` at `offset`.
    ///
    /// Errors if `id` is unknown, `offset` is below the end of the values
    /// pushed so far, a value contributing entries is not 8-byte aligned, or
    /// an offset overflows `u32`.
    pub fn push_value(&mut self, offset: u32, id: LayoutId) -> Result<(), PointerMapError> {
        let layout = self
            .layouts
            .layout(id)
            .ok_or(PointerMapError::UnknownLayout(id))?;
        self.push_layout(offset, id, layout)
    }

    /// Adds the value of type `ty` at `offset`. A primitive, reference,
    /// vector or function value needs no layout; a nominal resolves through
    /// its published layout.
    ///
    /// Errors as [`Self::push_value`] does, and on a bare type parameter or a
    /// nominal without a published layout.
    pub fn push_type(&mut self, offset: u32, ty: InternedType) -> Result<(), PointerMapError> {
        let view = view_type(ty);
        let is_pointer = match view {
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
            | Type::Signer => false,
            Type::ImmutRef { .. }
            | Type::MutRef { .. }
            | Type::Vector { .. }
            | Type::Function { .. } => true,
            Type::Nominal { .. } => {
                let id = self
                    .layouts
                    .layout_id(ty)
                    .ok_or(PointerMapError::TypeWithoutLayout)?;
                return self.push_value(offset, id);
            },
            Type::TypeParam { .. } => return Err(PointerMapError::TypeParameter),
        };
        let (size, _) = intrinsic_slot_size_and_align(view)
            .expect("a primitive, reference, vector or function type has an intrinsic size");
        self.record_value(offset, size, is_pointer)?;
        if is_pointer {
            self.push_slot(offset)
        } else {
            Ok(())
        }
    }

    /// Returns the completed map.
    pub fn finish(self) -> PointerMap {
        PointerMap {
            slots: self.slots.into_boxed_slice(),
            nested: self.nested.into_boxed_slice(),
            end: self.end,
        }
    }

    /// Same as [`Self::finish`], but errors if the last value pushed ends
    /// past `size`, the size of the region.
    pub fn finish_within(self, size: u32) -> Result<PointerMap, PointerMapError> {
        if self.values_end > size {
            return Err(PointerMapError::OutsideRegion {
                end: self.values_end,
                region_size: size,
            });
        }
        Ok(self.finish())
    }

    /// Same as [`Self::push_value`], for a caller that already looked up
    /// `layout`, the layout of `id`.
    fn push_layout(
        &mut self,
        offset: u32,
        id: LayoutId,
        layout: &ValueLayout,
    ) -> Result<(), PointerMapError> {
        match &layout.kind {
            LayoutKind::Bool
            | LayoutKind::UnsignedInt
            | LayoutKind::SignedInt
            | LayoutKind::Address
            | LayoutKind::Signer => self.record_value(offset, layout.size, false),
            LayoutKind::Ref
            | LayoutKind::Vector { .. }
            | LayoutKind::FrozenEnum { .. }
            | LayoutKind::Function => {
                self.record_value(offset, layout.size, true)?;
                self.push_slot(offset)
            },
            LayoutKind::Struct { fields } => {
                let pointers = fields.pointers();
                self.record_value(offset, layout.size, !pointers.is_empty())?;
                if pointers.is_empty() {
                    Ok(())
                } else if pointers.size() <= REFERENCE_SIZE {
                    self.push_shifted(offset, pointers)
                } else {
                    self.push_nested(offset, id, layout.size)
                }
            },
        }
    }

    /// Records a value of `size` bytes at `offset`. It must start at or after
    /// the end of the values and entries pushed so far, and be 8-byte aligned
    /// if it `contributes` entries.
    fn record_value(
        &mut self,
        offset: u32,
        size: u32,
        contributes: bool,
    ) -> Result<(), PointerMapError> {
        check_start(offset, self.values_end.max(self.end))?;
        if contributes {
            check_aligned(offset)?;
        }
        self.values_end = checked_end(offset, size)?;
        Ok(())
    }

    fn push_slot(&mut self, offset: u32) -> Result<(), PointerMapError> {
        self.end = checked_end(offset, SLOT_SIZE)?;
        self.slots.push(offset);
        Ok(())
    }

    fn push_nested(
        &mut self,
        offset: u32,
        layout: LayoutId,
        size: u32,
    ) -> Result<(), PointerMapError> {
        self.end = checked_end(offset, size)?;
        self.nested.push(NestedValue { offset, layout });
        Ok(())
    }

    /// Appends the entries of `map` at offsets relative to `offset`.
    fn push_shifted(&mut self, offset: u32, map: &PointerMap) -> Result<(), PointerMapError> {
        let end = checked_end(offset, map.end)?;
        // Every entry of `map` lies below `map.end`, so `offset` plus an entry
        // offset is below `end` and cannot overflow.
        self.slots
            .extend(map.slots.iter().map(|&slot| offset + slot));
        self.nested
            .extend(map.nested.iter().map(|value| NestedValue {
                offset: offset + value.offset,
                layout: value.layout,
            }));
        self.end = end;
        Ok(())
    }
}

/// Prints direct slot offsets followed by any nested offsets, for example `[0, 8]
/// nested=[16, 40]`.
impl fmt::Display for PointerMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.slots)?;
        if self.nested.is_empty() {
            return Ok(());
        }
        write!(f, " nested=[")?;
        for (position, value) in self.nested.iter().enumerate() {
            if position > 0 {
                write!(f, ", ")?;
            }
            write!(f, "{}", value.offset)?;
        }
        write!(f, "]")
    }
}

/// Why a [`PointerMap`], or the struct layout it is derived from, could not
/// be built, read or checked.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PointerMapError {
    #[error("layout {0:?} is not in the layout table")]
    UnknownLayout(LayoutId),

    #[error("nominal type has no published layout")]
    TypeWithoutLayout,

    #[error("a type parameter has no pointer map")]
    TypeParameter,

    #[error("offset {offset} + {extent} overflows u32")]
    OffsetOverflow { offset: u32, extent: u32 },

    #[error("entry at offset {offset} is not 8-byte aligned")]
    Misaligned { offset: u32 },

    #[error("value or entry at offset {offset} starts before the end {end} of the ones before it")]
    OutOfOrder { offset: u32, end: u32 },

    #[error("nested layout {layout:?} is not a struct")]
    NestedNotStruct { layout: LayoutId },

    #[error("nested layout {layout:?} has a {size}-byte map, no bigger than a reference")]
    NestedMapTooSmall { layout: LayoutId, size: usize },

    #[error("contents end at {end}, past the {region_size}-byte region")]
    OutsideRegion { end: u32, region_size: u32 },

    #[error("stored end {stored} differs from the derived end {derived}")]
    WrongEnd { stored: u32, derived: u32 },

    #[error("traced offset {offset} does not fit in u32")]
    TracedOffsetTooLarge { offset: usize },

    #[error("struct layout {layout:?} has a pointer map that differs from its fields")]
    MapDiffersFromFields { layout: LayoutId },
}

/// Bytes covered by a pointer slot.
const SLOT_SIZE: u32 = 8;

/// Bytes a slot adds to a map's size.
const SLOT_ENTRY_SIZE: usize = 4;

/// Bytes occupied by one nested entry (offset and layout ID).
const REFERENCE_SIZE: usize = 8;

/// The size and map of the struct layout `id`, for a nested value.
fn struct_layout_map<L: LayoutProvider + ?Sized>(
    layouts: &L,
    id: LayoutId,
) -> Result<(u32, &PointerMap), PointerMapError> {
    struct_layout_fields(layouts, id).map(|(size, fields)| (size, fields.pointers()))
}

/// Validates reachable struct layouts and caches them in `checked`. A failure
/// removes every entry added by this call.
fn check_layouts<L: LayoutProvider + ?Sized>(
    layouts: &L,
    mut work: Vec<LayoutId>,
    checked: &mut UnorderedSet<LayoutId>,
) -> Result<(), PointerMapError> {
    // Record newly visited layouts so a failed traversal can roll back its cache
    // entries.
    let mut marked = vec![];
    let result = check_reachable(layouts, &mut work, checked, &mut marked);
    if result.is_err() {
        for id in &marked {
            checked.remove(id);
        }
    }
    result
}

/// Checks each reachable struct map against its size and fields. Marking a layout
/// on first visit avoids duplicate work and terminates cycles.
fn check_reachable<L: LayoutProvider + ?Sized>(
    layouts: &L,
    work: &mut Vec<LayoutId>,
    checked: &mut UnorderedSet<LayoutId>,
    marked: &mut Vec<LayoutId>,
) -> Result<(), PointerMapError> {
    while let Some(id) = work.pop() {
        if !checked.insert(id) {
            continue;
        }
        marked.push(id);
        let (size, fields) = struct_layout_fields(layouts, id)?;
        let map = fields.pointers();
        map.check_entries(layouts, size)?;
        check_fields_map(layouts, id, fields, work)?;
        // In a cyclic layout table, a nested map entry can name a layout
        // unreachable through fields alone.
        work.extend(map.nested.iter().map(|value| value.layout));
    }
    Ok(())
}

/// Compares each stored entry with the entry implied by its field. Struct fields
/// use their stored maps here and are queued for independent validation.
fn check_fields_map<L: LayoutProvider + ?Sized>(
    layouts: &L,
    id: LayoutId,
    fields: &StructFields,
    work: &mut Vec<LayoutId>,
) -> Result<(), PointerMapError> {
    let differs = || PointerMapError::MapDiffersFromFields { layout: id };
    let map = fields.pointers();
    let mut slots = map.slots.iter().copied();
    let mut nested = map.nested.iter().copied();
    for field in fields.iter() {
        let layout = layouts
            .layout(field.id)
            .ok_or(PointerMapError::UnknownLayout(field.id))?;
        match &layout.kind {
            LayoutKind::Bool
            | LayoutKind::UnsignedInt
            | LayoutKind::SignedInt
            | LayoutKind::Address
            | LayoutKind::Signer => {},
            LayoutKind::Ref
            | LayoutKind::Vector { .. }
            | LayoutKind::FrozenEnum { .. }
            | LayoutKind::Function => {
                if slots.next() != Some(field.offset) {
                    return Err(differs());
                }
            },
            LayoutKind::Struct {
                fields: child_fields,
            } => {
                work.push(field.id);
                let child_map = child_fields.pointers();
                if child_map.is_empty() {
                    continue;
                }
                if child_map.size() > REFERENCE_SIZE {
                    let expected = NestedValue {
                        offset: field.offset,
                        layout: field.id,
                    };
                    if nested.next() != Some(expected) {
                        return Err(differs());
                    }
                    continue;
                }
                for &slot in child_map.slots.iter() {
                    let offset = field.offset.checked_add(slot).ok_or_else(differs)?;
                    if slots.next() != Some(offset) {
                        return Err(differs());
                    }
                }
                for value in child_map.nested.iter() {
                    let offset = field.offset.checked_add(value.offset).ok_or_else(differs)?;
                    let expected = NestedValue {
                        offset,
                        layout: value.layout,
                    };
                    if nested.next() != Some(expected) {
                        return Err(differs());
                    }
                }
            },
        }
    }
    if slots.next().is_some() || nested.next().is_some() {
        return Err(differs());
    }
    Ok(())
}

/// The size and fields of the struct layout `id`. Errors if the layout is
/// missing or is not a struct.
fn struct_layout_fields<L: LayoutProvider + ?Sized>(
    layouts: &L,
    id: LayoutId,
) -> Result<(u32, &StructFields), PointerMapError> {
    let layout = layouts
        .layout(id)
        .ok_or(PointerMapError::UnknownLayout(id))?;
    match &layout.kind {
        LayoutKind::Struct { fields } => Ok((layout.size, fields)),
        LayoutKind::Bool
        | LayoutKind::UnsignedInt
        | LayoutKind::SignedInt
        | LayoutKind::Address
        | LayoutKind::Signer
        | LayoutKind::Vector { .. }
        | LayoutKind::FrozenEnum { .. }
        | LayoutKind::Ref
        | LayoutKind::Function => Err(PointerMapError::NestedNotStruct { layout: id }),
    }
}

/// Pushes `values`, shifted by `base`, in reverse, so they pop in ascending
/// order.
fn push_pending(pending: &mut Vec<(usize, LayoutId)>, base: usize, values: &[NestedValue]) {
    pending.extend(
        values
            .iter()
            .rev()
            .map(|value| (base + value.offset as usize, value.layout)),
    );
}

/// Rejects a start offset below the previous exclusive end.
fn check_start(offset: u32, end: u32) -> Result<(), PointerMapError> {
    if offset < end {
        return Err(PointerMapError::OutOfOrder { offset, end });
    }
    Ok(())
}

fn check_aligned(offset: u32) -> Result<(), PointerMapError> {
    if !offset.is_multiple_of(SLOT_SIZE) {
        return Err(PointerMapError::Misaligned { offset });
    }
    Ok(())
}

fn checked_end(offset: u32, extent: u32) -> Result<u32, PointerMapError> {
    offset
        .checked_add(extent)
        .ok_or(PointerMapError::OffsetOverflow { offset, extent })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        interner::ModuleId,
        types::{EMPTY_TYPE_LIST, U64_TY},
        value_layout::{
            tests::struct_layout, BcsSize, FieldValueLayout, LayoutFlags, ValueLayout,
            ValueLayoutTable, ADDRESS_LAYOUT_ID, BOOL_LAYOUT_ID, FUNCTION_LAYOUT_ID, REF_LAYOUT_ID,
            SIGNER_LAYOUT_ID, U64_LAYOUT_ID, U8_LAYOUT_ID,
        },
        TRIVIAL_DESCRIPTOR_ID,
    };
    use mono_move_alloc::GlobalArenaPtr;
    use move_core_types::{ability::AbilitySet, account_address::AccountAddress};

    /// Publishes a struct layout of `size` bytes with one field per
    /// `(offset, id)`.
    fn push_struct(
        table: &mut ValueLayoutTable,
        size: u32,
        fields: &[(u32, LayoutId)],
    ) -> LayoutId {
        let layout = struct_layout(table, size, fields).unwrap();
        table.push_anonymous(layout)
    }

    /// Publishes a struct of `count` function values (one pointer slot each).
    fn push_pointers(table: &mut ValueLayoutTable, count: u32) -> LayoutId {
        let fields = (0..count)
            .map(|index| (8 * index, FUNCTION_LAYOUT_ID))
            .collect::<Vec<_>>();
        push_struct(table, 8 * count, &fields)
    }

    fn map_of(table: &ValueLayoutTable, id: LayoutId) -> PointerMap {
        PointerMap::of_value(table, id).unwrap()
    }

    fn nested(offset: u32, layout: LayoutId) -> NestedValue {
        NestedValue { offset, layout }
    }

    /// Every pointer slot the reader visits, in visit order.
    fn visited<L: LayoutProvider + ?Sized>(map: &PointerMap, table: &L, base: usize) -> Vec<usize> {
        let mut offsets = vec![];
        let mut pending = vec![];
        map.for_each_slot(table, base, &mut pending, |offset| {
            offsets.push(offset);
            Ok::<_, PointerMapError>(())
        })
        .unwrap();
        offsets
    }

    /// Derives sorted pointer offsets from struct fields without consulting their
    /// pointer maps.
    fn flattened(table: &ValueLayoutTable, id: LayoutId, base: usize) -> Vec<usize> {
        fn walk(table: &ValueLayoutTable, id: LayoutId, base: usize, out: &mut Vec<usize>) {
            let layout = table.layout(id).unwrap();
            match &layout.kind {
                LayoutKind::Bool
                | LayoutKind::UnsignedInt
                | LayoutKind::SignedInt
                | LayoutKind::Address
                | LayoutKind::Signer => {},
                LayoutKind::Ref
                | LayoutKind::Vector { .. }
                | LayoutKind::FrozenEnum { .. }
                | LayoutKind::Function => out.push(base),
                LayoutKind::Struct { fields } => {
                    for field in fields.iter() {
                        walk(table, field.id, base + field.offset as usize, out);
                    }
                },
            }
        }
        let mut out = vec![];
        walk(table, id, base, &mut out);
        out.sort_unstable();
        out
    }

    // ----- Build rule -----

    #[test]
    fn scalars_contribute_nothing() {
        let mut table = ValueLayoutTable::new();
        let id = push_struct(&mut table, 80, &[
            (0, BOOL_LAYOUT_ID),
            (1, U8_LAYOUT_ID),
            (8, U64_LAYOUT_ID),
            (16, ADDRESS_LAYOUT_ID),
            (48, SIGNER_LAYOUT_ID),
        ]);
        let map = map_of(&table, id);
        assert!(map.is_empty());
        assert_eq!(map.end(), 0);
    }

    #[test]
    fn pointer_kinds_contribute_one_slot_each() {
        let mut table = ValueLayoutTable::new();
        let vector = table.push_anonymous(ValueLayout::vector(
            U64_TY,
            U64_LAYOUT_ID,
            TRIVIAL_DESCRIPTOR_ID,
        ));
        let frozen_enum = table.push_anonymous(ValueLayout::frozen_enum(
            U64_TY,
            TRIVIAL_DESCRIPTOR_ID,
            Box::new([]),
            8,
            BcsSize::AtLeast(1),
        ));
        // A reference is 16 bytes; only its first word is a pointer.
        let id = push_struct(&mut table, 48, &[
            (0, REF_LAYOUT_ID),
            (16, vector),
            (24, U64_LAYOUT_ID),
            (32, frozen_enum),
            (40, FUNCTION_LAYOUT_ID),
        ]);
        let map = map_of(&table, id);
        assert_eq!(map.slots(), [0, 16, 32, 40]);
        assert!(map.nested().is_empty());
        assert_eq!(map.end(), 48);
    }

    #[test]
    fn struct_with_empty_map_contributes_nothing() {
        let mut table = ValueLayoutTable::new();
        let scalars = push_struct(&mut table, 16, &[(0, U64_LAYOUT_ID), (8, U64_LAYOUT_ID)]);
        let id = push_struct(&mut table, 24, &[(0, scalars), (16, FUNCTION_LAYOUT_ID)]);
        let map = map_of(&table, id);
        assert_eq!(map.slots(), [16]);
        assert!(map.nested().is_empty());
        assert_eq!(map.end(), 24);
    }

    #[test]
    fn small_struct_maps_are_copied_shifted() {
        let mut table = ValueLayoutTable::new();
        let one = push_pointers(&mut table, 1);
        let two = push_pointers(&mut table, 2);
        let id = push_struct(&mut table, 40, &[
            (0, U64_LAYOUT_ID),
            (8, one),
            (16, two),
            (32, U64_LAYOUT_ID),
        ]);
        let map = map_of(&table, id);
        assert_eq!(map.slots(), [8, 16, 24]);
        assert!(map.nested().is_empty());
        assert_eq!(map.end(), 32);
    }

    #[test]
    fn three_slot_struct_is_referenced() {
        // Two direct offsets fit in one 8-byte nested entry. Three require 12
        // bytes.
        let mut table = ValueLayoutTable::new();
        // The trailing scalar extends the child to 32 bytes. Its last pointer ends
        // at 24.
        let three = push_struct(&mut table, 32, &[
            (0, FUNCTION_LAYOUT_ID),
            (8, FUNCTION_LAYOUT_ID),
            (16, FUNCTION_LAYOUT_ID),
            (24, U64_LAYOUT_ID),
        ]);
        assert_eq!(map_of(&table, three).end(), 24);
        let id = push_struct(&mut table, 40, &[(0, U64_LAYOUT_ID), (8, three)]);
        let map = map_of(&table, id);
        assert!(map.slots().is_empty());
        assert_eq!(map.nested(), [nested(8, three)]);
        // The nested entry includes the trailing scalar and ends at 8 + 32.
        assert_eq!(map.end(), 40);
    }

    #[test]
    fn single_nested_value_is_copied_through_wrappers() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let wrapper = push_struct(&mut table, 24, &[(0, three)]);
        let outer = push_struct(&mut table, 32, &[(0, U64_LAYOUT_ID), (8, wrapper)]);
        assert_eq!(map_of(&table, wrapper).nested(), [nested(0, three)]);
        // The wrapper's map is one 8-byte reference, so it is copied and the
        // reference points straight at the three-slot struct.
        let map = map_of(&table, outer);
        assert_eq!(map.nested(), [nested(8, three)]);
        assert_eq!(map.end(), 32);
    }

    #[test]
    fn mixed_map_keeps_slots_and_nested_values_apart() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let id = push_struct(&mut table, 48, &[
            (0, FUNCTION_LAYOUT_ID),
            (8, three),
            (32, U64_LAYOUT_ID),
            (40, FUNCTION_LAYOUT_ID),
        ]);
        let map = map_of(&table, id);
        assert_eq!(map.slots(), [0, 40]);
        assert_eq!(map.nested(), [nested(8, three)]);
        assert_eq!(map.end(), 48);
    }

    #[test]
    fn of_value_of_a_struct_is_its_own_map() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let map = map_of(&table, three);
        assert_eq!(map.slots(), [0, 8, 16]);
        assert!(map.nested().is_empty());
        assert_eq!(map_of(&table, FUNCTION_LAYOUT_ID).slots(), [0]);
        assert!(map_of(&table, U64_LAYOUT_ID).is_empty());
    }

    // ----- Types -----

    static U8_VECTOR: Type = Type::Vector {
        elem: crate::types::U8_TY,
    };
    static U64_REF: Type = Type::ImmutRef { inner: U64_TY };
    static FUNCTION: Type = Type::Function {
        args: EMPTY_TYPE_LIST,
        results: EMPTY_TYPE_LIST,
        abilities: AbilitySet::EMPTY,
    };
    static TYPE_PARAM: Type = Type::TypeParam { idx: 0 };
    static MODULE_ID: ModuleId =
        ModuleId::new(AccountAddress::ONE, GlobalArenaPtr::from_static("m"));
    static NOMINAL: Type = Type::Nominal {
        module_id: GlobalArenaPtr::from_static(&MODULE_ID),
        name: GlobalArenaPtr::from_static("S"),
        ty_args: EMPTY_TYPE_LIST,
    };

    #[test]
    fn push_type_needs_no_layout_for_one_slot_types() {
        let table = ValueLayoutTable::new();
        let mut builder = PointerMapBuilder::new(&table);
        builder.push_type(0, U64_TY).unwrap();
        builder
            .push_type(8, GlobalArenaPtr::from_static(&U8_VECTOR))
            .unwrap();
        builder
            .push_type(16, GlobalArenaPtr::from_static(&U64_REF))
            .unwrap();
        builder
            .push_type(32, GlobalArenaPtr::from_static(&FUNCTION))
            .unwrap();
        let map = builder.finish();
        assert_eq!(map.slots(), [8, 16, 32]);
        assert_eq!(map.end(), 40);
    }

    #[test]
    fn push_type_resolves_nominals_through_their_layout() {
        let mut table = ValueLayoutTable::new();
        let nominal = GlobalArenaPtr::from_static(&NOMINAL);
        let mut builder = PointerMapBuilder::new(&table);
        assert_eq!(
            builder.push_type(0, nominal),
            Err(PointerMapError::TypeWithoutLayout)
        );

        let fields = (0..3)
            .map(|index| FieldValueLayout {
                offset: 8 * index,
                id: FUNCTION_LAYOUT_ID,
                name: GlobalArenaPtr::from_static("f"),
            })
            .collect::<Box<[_]>>();
        let layout = ValueLayout::struct_layout(
            &table,
            Some(nominal),
            24,
            8,
            BcsSize::AtLeast(0),
            LayoutFlags::empty(),
            fields,
        )
        .unwrap();
        let id = table.push(layout);
        let mut builder = PointerMapBuilder::new(&table);
        builder.push_type(8, nominal).unwrap();
        assert_eq!(builder.finish().nested(), [nested(8, id)]);
        assert_eq!(PointerMap::of_type(&table, nominal).unwrap().slots(), [
            0, 8, 16
        ]);
    }

    #[test]
    fn push_type_rejects_a_type_parameter() {
        let table = ValueLayoutTable::new();
        let ty = GlobalArenaPtr::from_static(&TYPE_PARAM);
        assert_eq!(
            PointerMapBuilder::new(&table).push_type(0, ty),
            Err(PointerMapError::TypeParameter)
        );
        assert_eq!(
            PointerMap::of_type(&table, ty),
            Err(PointerMapError::TypeParameter)
        );
    }

    // ----- Builder errors -----

    #[test]
    fn builder_rejects_an_offset_below_the_end() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(0, three).unwrap();
        // The nested value covers [0, 24), so even a scalar may not start in
        // it.
        assert_eq!(
            builder.push_value(16, U64_LAYOUT_ID),
            Err(PointerMapError::OutOfOrder {
                offset: 16,
                end: 24
            })
        );
        builder.push_value(24, FUNCTION_LAYOUT_ID).unwrap();
        assert_eq!(
            builder.push_value(8, FUNCTION_LAYOUT_ID),
            Err(PointerMapError::OutOfOrder { offset: 8, end: 32 })
        );
    }

    #[test]
    fn builder_rejects_misaligned_entries() {
        let mut table = ValueLayoutTable::new();
        let one = push_pointers(&mut table, 1);
        let three = push_pointers(&mut table, 3);
        let mut builder = PointerMapBuilder::new(&table);
        // The map builder requires 8-byte alignment only for values that contribute
        // pointer entries.
        builder.push_value(3, U8_LAYOUT_ID).unwrap();
        for id in [FUNCTION_LAYOUT_ID, one, three] {
            assert_eq!(
                builder.push_value(4, id),
                Err(PointerMapError::Misaligned { offset: 4 })
            );
        }
    }

    #[test]
    fn builder_rejects_overflow_and_unknown_layouts() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let mut builder = PointerMapBuilder::new(&table);
        let last = u32::MAX - 7;
        assert_eq!(
            builder.push_value(last, three),
            Err(PointerMapError::OffsetOverflow {
                offset: last,
                extent: 24
            })
        );
        assert_eq!(
            builder.push_value(last + 1, FUNCTION_LAYOUT_ID),
            Err(PointerMapError::Misaligned { offset: last + 1 })
        );
        assert_eq!(
            builder.push_value(last, FUNCTION_LAYOUT_ID),
            Err(PointerMapError::OffsetOverflow {
                offset: last,
                extent: 8
            })
        );
        let unknown = LayoutId::from_usize(1000);
        assert_eq!(
            builder.push_value(0, unknown),
            Err(PointerMapError::UnknownLayout(unknown))
        );
        builder.push_value(last - 8, FUNCTION_LAYOUT_ID).unwrap();
        assert_eq!(builder.finish().end(), last);
    }

    /// Both builder entry points reserve the full width of each value, including
    /// pointer-free fields and the scalar offset word of a reference.
    #[test]
    fn builder_rejects_a_value_overlapping_a_pointer_free_value() {
        let mut table = ValueLayoutTable::new();
        let scalars = push_struct(&mut table, 16, &[(0, U64_LAYOUT_ID), (8, U64_LAYOUT_ID)]);
        let function = GlobalArenaPtr::from_static(&FUNCTION);
        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(0, U64_LAYOUT_ID).unwrap();
        assert_eq!(
            builder.push_value(0, FUNCTION_LAYOUT_ID),
            Err(PointerMapError::OutOfOrder { offset: 0, end: 8 })
        );
        builder.push_value(8, scalars).unwrap();
        assert_eq!(
            builder.push_value(16, FUNCTION_LAYOUT_ID),
            Err(PointerMapError::OutOfOrder {
                offset: 16,
                end: 24
            })
        );
        assert_eq!(
            builder.push_type(16, function),
            Err(PointerMapError::OutOfOrder {
                offset: 16,
                end: 24
            })
        );
        builder.push_type(24, function).unwrap();
        assert_eq!(builder.finish().slots(), [24]);

        let mut builder = PointerMapBuilder::new(&table);
        builder
            .push_type(0, GlobalArenaPtr::from_static(&U64_REF))
            .unwrap();
        assert_eq!(
            builder.push_type(8, U64_TY),
            Err(PointerMapError::OutOfOrder { offset: 8, end: 16 })
        );
    }

    /// A zero-sized value allows the next value to start at the same offset and
    /// still sets a lower bound on that offset.
    #[test]
    fn builder_accepts_a_zero_sized_value_sharing_an_offset() {
        let mut table = ValueLayoutTable::new();
        let empty = push_struct(&mut table, 0, &[]);
        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(8, empty).unwrap();
        builder.push_value(8, FUNCTION_LAYOUT_ID).unwrap();
        builder.push_value(16, empty).unwrap();
        builder.push_value(16, empty).unwrap();
        let map = builder.finish_within(16).unwrap();
        assert_eq!(map.slots(), [8]);
        assert_eq!(map.end(), 16);

        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(8, empty).unwrap();
        assert_eq!(
            builder.push_value(0, U8_LAYOUT_ID),
            Err(PointerMapError::OutOfOrder { offset: 0, end: 8 })
        );
    }

    /// The region bound applies to the full width of the last value, including a
    /// pointer-free one.
    #[test]
    fn finish_within_rejects_a_value_past_the_region() {
        let table = ValueLayoutTable::new();
        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(0, FUNCTION_LAYOUT_ID).unwrap();
        builder.push_value(8, U64_LAYOUT_ID).unwrap();
        assert_eq!(
            builder.finish_within(12),
            Err(PointerMapError::OutsideRegion {
                end: 16,
                region_size: 12
            })
        );

        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(8, FUNCTION_LAYOUT_ID).unwrap();
        assert_eq!(
            builder.finish_within(8),
            Err(PointerMapError::OutsideRegion {
                end: 16,
                region_size: 8
            })
        );

        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(0, FUNCTION_LAYOUT_ID).unwrap();
        builder.push_value(8, U64_LAYOUT_ID).unwrap();
        let map = builder.finish_within(16).unwrap();
        assert_eq!(map.slots(), [0]);
        assert_eq!(map.end(), 8);
    }

    #[test]
    fn from_slots_validates_the_slots() {
        let map = PointerMap::from_slots(vec![0, 8, 24]).unwrap();
        assert_eq!(map.slots(), [0, 8, 24]);
        assert_eq!(map.end(), 32);
        assert_eq!(PointerMap::from_slots(vec![]).unwrap(), PointerMap::empty());
        assert_eq!(
            PointerMap::from_slots(vec![8, 8]),
            Err(PointerMapError::OutOfOrder { offset: 8, end: 16 })
        );
        assert_eq!(
            PointerMap::from_slots(vec![12]),
            Err(PointerMapError::Misaligned { offset: 12 })
        );
        assert_eq!(
            PointerMap::from_slots(vec![u32::MAX - 7]),
            Err(PointerMapError::OffsetOverflow {
                offset: u32::MAX - 7,
                extent: 8
            })
        );
    }

    // ----- Reader -----

    /// Publishes `S0 { a: F, b: F }` and `Sk { a: Sk-1, b: Sk-1 }` up to
    /// `levels` declarations, with function values as the leaves. Returns the
    /// ids from `S0` up.
    fn push_chain(table: &mut ValueLayoutTable, levels: usize) -> Vec<LayoutId> {
        let mut ids = vec![push_pointers(table, 2)];
        for level in 1..levels {
            let below = ids[level - 1];
            let size = table.layout(below).unwrap().size;
            ids.push(push_struct(table, 2 * size, &[(0, below), (size, below)]));
        }
        ids
    }

    #[test]
    fn reader_follows_a_nested_chain() {
        let mut table = ValueLayoutTable::new();
        let chain = push_chain(&mut table, 8);
        // `S1` copies both of its `S0`s; `S2` and up refer to their halves.
        assert_eq!(map_of(&table, chain[1]).slots(), [0, 8, 16, 24]);
        for (level, &id) in chain.iter().enumerate().skip(2) {
            let map = map_of(&table, id);
            let half = table.layout(id).unwrap().size / 2;
            assert_eq!(map.nested(), [
                nested(0, chain[level - 1]),
                nested(half, chain[level - 1])
            ]);
        }

        let top = *chain.last().unwrap();
        let map = map_of(&table, top);
        let mut offsets = visited(&map, &table, 64);
        assert_eq!(offsets.len(), 1 << 8);
        offsets.sort_unstable();
        assert_eq!(offsets, flattened(&table, top, 64));
    }

    #[test]
    fn reader_visits_own_slots_then_nested_values() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let id = push_struct(&mut table, 48, &[
            (0, FUNCTION_LAYOUT_ID),
            (8, three),
            (32, U64_LAYOUT_ID),
            (40, FUNCTION_LAYOUT_ID),
        ]);
        let map = map_of(&table, id);
        assert_eq!(visited(&map, &table, 0), [0, 40, 8, 16, 24]);
    }

    #[test]
    fn reader_restores_pending() {
        let mut table = ValueLayoutTable::new();
        let chain = push_chain(&mut table, 5);
        let map = map_of(&table, chain[4]);
        let sentinel = (7, FUNCTION_LAYOUT_ID);
        let mut pending = vec![sentinel];
        let mut count = 0;
        map.for_each_slot(&table, 0, &mut pending, |_| {
            count += 1;
            Ok::<_, PointerMapError>(())
        })
        .unwrap();
        assert_eq!(count, 1 << 5);
        assert_eq!(pending, [sentinel]);

        // A visitor error must also restore the original work list.
        let result = map.for_each_slot(&table, 0, &mut pending, |offset| {
            if offset == 8 {
                Err(PointerMapError::TypeParameter)
            } else {
                Ok(())
            }
        });
        assert_eq!(result, Err(PointerMapError::TypeParameter));
        assert_eq!(pending, [sentinel]);
    }

    #[test]
    fn reader_leaves_pending_untouched_without_nested_values() {
        let mut table = ValueLayoutTable::new();
        let two = push_pointers(&mut table, 2);
        let map = map_of(&table, two);
        let mut pending = Vec::new();
        let mut offsets = vec![];
        map.for_each_slot(&table, 16, &mut pending, |offset| {
            offsets.push(offset);
            Ok::<_, PointerMapError>(())
        })
        .unwrap();
        assert_eq!(offsets, [16, 24]);
        assert_eq!(pending.capacity(), 0);
    }

    #[test]
    fn reader_reports_a_missing_nested_layout() {
        let mut table = ValueLayoutTable::new();
        let chain = push_chain(&mut table, 3);
        let map = map_of(&table, chain[2]);
        let mut pending = vec![];
        // A table that lacks the nested layouts.
        let fresh = ValueLayoutTable::new();
        let result = map.for_each_slot(&fresh, 0, &mut pending, |_| Ok::<_, PointerMapError>(()));
        assert_eq!(result, Err(PointerMapError::UnknownLayout(chain[1])));
        assert!(pending.is_empty());
    }

    #[test]
    fn reader_matches_the_flattened_fields() {
        let mut table = ValueLayoutTable::new();
        let chain = push_chain(&mut table, 6);
        let three = push_pointers(&mut table, 3);
        // `chain[2]` is 64 bytes.
        let id = push_struct(&mut table, 96, &[
            (0, three),
            (24, FUNCTION_LAYOUT_ID),
            (32, chain[2]),
        ]);
        let mut offsets = visited(&map_of(&table, id), &table, 0);
        offsets.sort_unstable();
        assert_eq!(offsets, flattened(&table, id, 0));
        assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]));
    }

    // ----- Check -----

    #[test]
    fn check_accepts_built_maps() {
        let mut table = ValueLayoutTable::new();
        let chain = push_chain(&mut table, 6);
        for &id in &chain {
            let size = table.layout(id).unwrap().size;
            map_of(&table, id)
                .check(&table, size, &mut UnorderedSet::new())
                .unwrap();
        }
        let map = map_of(&table, chain[5]);
        let size = table.layout(chain[5]).unwrap().size;
        assert_eq!(
            map.check(&table, size - 8, &mut UnorderedSet::new()),
            Err(PointerMapError::OutsideRegion {
                end: size,
                region_size: size - 8
            })
        );
        PointerMap::empty()
            .check(&table, 0, &mut UnorderedSet::new())
            .unwrap();
    }

    #[test]
    fn check_rejects_corrupted_maps() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let two = push_pointers(&mut table, 2);
        let corrupt = |slots: &[u32], nested: &[NestedValue], end: u32| PointerMap {
            slots: slots.into(),
            nested: nested.into(),
            end,
        };
        let cases = [
            (corrupt(&[4], &[], 12), PointerMapError::Misaligned {
                offset: 4,
            }),
            (corrupt(&[8, 0], &[], 16), PointerMapError::OutOfOrder {
                offset: 0,
                end: 16,
            }),
            (corrupt(&[8, 8], &[], 16), PointerMapError::OutOfOrder {
                offset: 8,
                end: 16,
            }),
            (
                corrupt(&[16], &[nested(0, three)], 24),
                PointerMapError::OutOfOrder {
                    offset: 16,
                    end: 24,
                },
            ),
            (corrupt(&[0], &[], 16), PointerMapError::WrongEnd {
                stored: 16,
                derived: 8,
            }),
            (corrupt(&[56], &[], 64), PointerMapError::OutsideRegion {
                end: 64,
                region_size: 48,
            }),
            (
                corrupt(&[], &[nested(0, U64_LAYOUT_ID)], 8),
                PointerMapError::NestedNotStruct {
                    layout: U64_LAYOUT_ID,
                },
            ),
            (
                corrupt(&[], &[nested(0, two)], 16),
                PointerMapError::NestedMapTooSmall {
                    layout: two,
                    size: 8,
                },
            ),
            (
                corrupt(&[], &[nested(0, LayoutId::from_usize(1000))], 8),
                PointerMapError::UnknownLayout(LayoutId::from_usize(1000)),
            ),
        ];
        for (map, expected) in cases {
            assert_eq!(
                map.check(&table, 48, &mut UnorderedSet::new()),
                Err(expected),
                "{map:?}"
            );
        }
    }

    #[test]
    fn check_rejects_a_corrupted_nested_map() {
        let mut table = ValueLayoutTable::new();
        // A three-pointer layout shrunk after it was built, so its map no
        // longer lies within it.
        let mut layout = struct_layout(&table, 24, &[
            (0, FUNCTION_LAYOUT_ID),
            (8, FUNCTION_LAYOUT_ID),
            (16, FUNCTION_LAYOUT_ID),
        ])
        .unwrap();
        layout.size = 16;
        let bad = table.push_anonymous(layout);
        let map = PointerMap {
            slots: Box::new([]),
            nested: Box::new([nested(0, bad)]),
            end: 16,
        };
        assert_eq!(
            map.check(&table, 16, &mut UnorderedSet::new()),
            Err(PointerMapError::OutsideRegion {
                end: 24,
                region_size: 16
            })
        );
    }

    #[test]
    fn check_does_not_record_a_layout_whose_nested_map_fails() {
        let mut table = ValueLayoutTable::new();
        // `bad` is a three-pointer layout shrunk to 16 bytes, so its own map
        // ends past it. `outer` holds two of them and passes on its own.
        let mut layout = struct_layout(&table, 24, &[
            (0, FUNCTION_LAYOUT_ID),
            (8, FUNCTION_LAYOUT_ID),
            (16, FUNCTION_LAYOUT_ID),
        ])
        .unwrap();
        layout.size = 16;
        let bad = table.push_anonymous(layout);
        let outer = push_struct(&mut table, 32, &[(0, bad), (16, bad)]);
        assert_eq!(map_of(&table, outer).nested(), [
            nested(0, bad),
            nested(16, bad)
        ]);
        let map = PointerMap {
            slots: Box::new([]),
            nested: Box::new([nested(0, outer)]),
            end: 32,
        };
        let expected = Err(PointerMapError::OutsideRegion {
            end: 24,
            region_size: 16,
        });
        // Retrying with the same cache must still detect the invalid child.
        let mut checked = UnorderedSet::new();
        assert_eq!(map.check(&table, 32, &mut checked), expected);
        assert!(checked.is_empty());
        assert_eq!(map.check(&table, 32, &mut checked), expected);
        assert!(checked.is_empty());

        // A passing check records every layout it reached, including `chain[0]`,
        // which `chain[1]` copies and reaches only through its fields.
        let chain = push_chain(&mut table, 4);
        let size = table.layout(chain[3]).unwrap().size;
        map_of(&table, chain[3])
            .check(&table, size, &mut checked)
            .unwrap();
        assert_eq!(checked.len(), 3);
        assert!(chain[..3].iter().all(|id| checked.contains(id)));
    }

    /// An invalid map can contain tied offsets. Even then, `entries` yields the
    /// slot first.
    #[test]
    fn entries_merge_slots_and_nested_values_by_offset() {
        let mut table = ValueLayoutTable::new();
        let three = push_pointers(&mut table, 3);
        let id = push_struct(&mut table, 48, &[
            (0, FUNCTION_LAYOUT_ID),
            (8, three),
            (32, U64_LAYOUT_ID),
            (40, FUNCTION_LAYOUT_ID),
        ]);
        assert_eq!(map_of(&table, id).entries().collect::<Vec<_>>(), [
            MapEntry::Slot(0),
            MapEntry::Nested(nested(8, three)),
            MapEntry::Slot(40),
        ]);
        let tied = PointerMap {
            slots: Box::new([8, 40]),
            nested: Box::new([nested(8, three), nested(16, three)]),
            end: 48,
        };
        assert_eq!(tied.entries().collect::<Vec<_>>(), [
            MapEntry::Slot(8),
            MapEntry::Nested(nested(8, three)),
            MapEntry::Nested(nested(16, three)),
            MapEntry::Slot(40),
        ]);
    }

    /// The same `child` ID denotes a pointer-free layout during construction and a
    /// pointer-bearing layout during verification.
    fn diverging_tables(
        pointer_free: ValueLayout,
        pointer_bearing: ValueLayout,
    ) -> (ValueLayoutTable, ValueLayoutTable, LayoutId) {
        let mut built = ValueLayoutTable::new();
        let mut checked = ValueLayoutTable::new();
        let child = built.push_anonymous(pointer_free);
        assert_eq!(checked.push_anonymous(pointer_bearing), child);
        (built, checked, child)
    }

    /// Builds `{ f: function, g: child }` with a pointer-free `g`, then publishes
    /// it where `g` contains pointers. The stored map covers only `f`.
    fn diverging_parent(
        pointer_free: ValueLayout,
        pointer_bearing: ValueLayout,
    ) -> (ValueLayoutTable, LayoutId) {
        let size = pointer_free.size;
        let (built, mut checked, child) = diverging_tables(pointer_free, pointer_bearing);
        let parent =
            struct_layout(&built, 8 + size, &[(0, FUNCTION_LAYOUT_ID), (8, child)]).unwrap();
        let parent = checked.push_anonymous(parent);
        (checked, parent)
    }

    /// A struct of `count` `u64`s or function values, `8 * count` bytes, as
    /// an unpublished layout.
    fn struct_of(count: u32, id: LayoutId) -> ValueLayout {
        let fields = (0..count).map(|index| (8 * index, id)).collect::<Vec<_>>();
        struct_layout(&ValueLayoutTable::new(), 8 * count, &fields).unwrap()
    }

    /// A missing pointer must fail verification whether the field contributes a
    /// direct slot, inlined entries, or a nested entry. Failure must leave the
    /// cache empty.
    #[test]
    fn check_struct_layout_rejects_a_map_missing_a_field_pointer() {
        let cases = [
            (ValueLayout::u64(), ValueLayout::function()),
            (
                struct_of(1, U64_LAYOUT_ID),
                struct_of(1, FUNCTION_LAYOUT_ID),
            ),
            (
                struct_of(3, U64_LAYOUT_ID),
                struct_of(3, FUNCTION_LAYOUT_ID),
            ),
        ];
        for (pointer_free, pointer_bearing) in cases {
            let (table, parent) = diverging_parent(pointer_free, pointer_bearing);
            assert_eq!(map_of(&table, parent).slots(), [0]);
            let mut checked = UnorderedSet::new();
            assert_eq!(
                PointerMap::check_struct_layout(&table, parent, &mut checked),
                Err(PointerMapError::MapDiffersFromFields { layout: parent })
            );
            assert!(checked.is_empty());
        }
    }

    /// The outer map agrees with its immediate fields because the inner struct
    /// advertises an empty map. Following the field layout exposes the missing
    /// function pointer.
    #[test]
    fn check_follows_struct_fields_to_a_wrong_map() {
        let (built, mut table, child) = diverging_tables(
            struct_of(1, U64_LAYOUT_ID),
            struct_of(1, FUNCTION_LAYOUT_ID),
        );
        let inner = struct_layout(&built, 8, &[(0, child)]).unwrap();
        let inner = table.push_anonymous(inner);
        assert!(map_of(&table, inner).is_empty());
        let three = push_pointers(&mut table, 3);
        let outer = push_struct(&mut table, 40, &[
            (0, three),
            (24, inner),
            (32, FUNCTION_LAYOUT_ID),
        ]);
        PointerMap::check_struct_layout(&table, outer, &mut UnorderedSet::new())
            .expect_err("`inner` disagrees with its fields");
        let mut builder = PointerMapBuilder::new(&table);
        builder.push_value(0, outer).unwrap();
        let map = builder.finish();
        assert_eq!(map.nested(), [nested(0, outer)]);
        let mut checked = UnorderedSet::new();
        assert_eq!(
            map.check(&table, 40, &mut checked),
            Err(PointerMapError::MapDiffersFromFields { layout: inner })
        );
        assert!(checked.is_empty());
    }

    /// In the verification table, the struct's only field points back to the struct
    /// itself. Its map still names the child copied from the original field layout.
    /// Following that nested entry exposes a 32-byte map in a 24-byte child. The
    /// failed check must leave the cache empty.
    #[test]
    fn check_follows_nested_values_no_field_leads_to() {
        let mut built = ValueLayoutTable::new();
        let mut checked = ValueLayoutTable::new();
        let bad = push_pointers(&mut built, 3);
        let mut shrunk = struct_of(4, FUNCTION_LAYOUT_ID);
        shrunk.size = 24;
        assert_eq!(checked.push_anonymous(shrunk), bad);
        let wrapper = push_struct(&mut built, 24, &[(0, bad)]);
        let looped = struct_layout(&built, 24, &[(0, wrapper)]).unwrap();
        let looped = checked.push_anonymous(looped);
        assert_eq!(looped, wrapper);
        assert_eq!(map_of(&checked, looped).nested(), [nested(0, bad)]);
        let mut checked_layouts = UnorderedSet::new();
        assert_eq!(
            PointerMap::check_struct_layout(&checked, looped, &mut checked_layouts),
            Err(PointerMapError::OutsideRegion {
                end: 32,
                region_size: 24
            })
        );
        assert!(checked_layouts.is_empty());
    }

    /// Checks that built struct layouts pass `check_struct_layout`: scalars,
    /// every pointer kind, copied and nested children, an empty child, and a
    /// deep chain.
    #[test]
    fn check_struct_layout_accepts_built_layouts() {
        let mut table = ValueLayoutTable::new();
        let empty = push_struct(&mut table, 0, &[]);
        let one = push_pointers(&mut table, 1);
        let three = push_pointers(&mut table, 3);
        let wrapper = push_struct(&mut table, 24, &[(0, three)]);
        let vector = table.push_anonymous(ValueLayout::vector(
            U64_TY,
            U64_LAYOUT_ID,
            TRIVIAL_DESCRIPTOR_ID,
        ));
        let frozen_enum = table.push_anonymous(ValueLayout::frozen_enum(
            U64_TY,
            TRIVIAL_DESCRIPTOR_ID,
            Box::new([]),
            8,
            BcsSize::AtLeast(1),
        ));
        let mut ids = vec![
            push_struct(&mut table, 80, &[
                (0, BOOL_LAYOUT_ID),
                (8, U64_LAYOUT_ID),
                (16, ADDRESS_LAYOUT_ID),
                (48, SIGNER_LAYOUT_ID),
            ]),
            push_struct(&mut table, 48, &[
                (0, REF_LAYOUT_ID),
                (16, vector),
                (24, frozen_enum),
                (32, FUNCTION_LAYOUT_ID),
                (40, empty),
                (40, one),
            ]),
            push_struct(&mut table, 64, &[
                (0, wrapper),
                (24, one),
                (32, three),
                (56, U64_LAYOUT_ID),
            ]),
        ];
        ids.extend(push_chain(&mut table, 8));
        for id in ids {
            PointerMap::check_struct_layout(&table, id, &mut UnorderedSet::new()).unwrap();
        }
    }

    // ----- Lookups -----

    /// A layout provider that counts its layout lookups.
    struct CountingLayouts<'a> {
        table: &'a ValueLayoutTable,
        lookups: std::cell::Cell<usize>,
    }

    impl<'a> CountingLayouts<'a> {
        fn new(table: &'a ValueLayoutTable) -> Self {
            Self {
                table,
                lookups: std::cell::Cell::new(0),
            }
        }
    }

    impl LayoutProvider for CountingLayouts<'_> {
        fn layout(&self, id: LayoutId) -> Option<&ValueLayout> {
            self.lookups.set(self.lookups.get() + 1);
            self.table.layout(id)
        }

        fn layout_id(&self, ty: InternedType) -> Option<LayoutId> {
            self.table.layout_id(ty)
        }
    }

    #[test]
    fn reading_a_flat_map_looks_up_no_layouts() {
        let mut table = ValueLayoutTable::new();
        let chain = push_chain(&mut table, 2);
        let map = map_of(&table, chain[1]);
        assert!(map.nested().is_empty());
        let counting = CountingLayouts::new(&table);
        assert_eq!(visited(&map, &counting, 0), [0, 8, 16, 24]);
        assert_eq!(counting.lookups.get(), 0);
    }

    #[test]
    fn building_a_chain_looks_up_each_field_once() {
        // `L0 { a: F, b: F }`, then `Lk { a: Lk-1, b: Lk-1 }`: the top holds
        // 2^20 pointers, but each level's map is built from the maps of the
        // level below.
        const LEVELS: usize = 20;
        let mut table = ValueLayoutTable::new();
        let mut lookups = 0;
        let mut below = FUNCTION_LAYOUT_ID;
        let mut below_size = 8;
        for _ in 0..LEVELS {
            let counting = CountingLayouts::new(&table);
            let layout = struct_layout(&counting, 2 * below_size, &[
                (0, below),
                (below_size, below),
            ])
            .unwrap();
            lookups += counting.lookups.get();
            below = table.push_anonymous(layout);
            below_size *= 2;
        }
        assert_eq!(lookups, 2 * LEVELS);
        assert_eq!(map_of(&table, below).nested().len(), 2);
    }
}
