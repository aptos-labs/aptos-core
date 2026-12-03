// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Object descriptors and the [`DescriptorProvider`] trait.
//!
//! An [`ObjectDescriptor`] tells the GC how to trace internal pointers
//! within a single heap object. A few entries are reserved at fixed
//! [`DescriptorId`] slots. Producers (the global context, tests) append
//! user descriptors starting at [`RESERVED_DESCRIPTOR_COUNT`]; consumers
//! (the runtime) look them up through a [`DescriptorProvider`].

use crate::{
    types::InternedType,
    value_layout::{LayoutId, LayoutProvider, ValueLayout, ValueLayoutTable},
    DescriptorId, PointerMap,
};

// ---------------------------------------------------------------------------
// Object descriptors (for GC tracing)
// ---------------------------------------------------------------------------

/// Describes the reference layout of a heap object so the GC knows how to
/// trace internal pointers. Only one level of indirection is described;
/// pointed-to objects are self-describing via their own headers.
///
/// External code creates descriptors through the validating constructors
/// ([`Self::new_vector`], [`Self::new_struct`], [`Self::new_enum`],
/// [`Self::new_captured_data`]) which return `anyhow::Result`. `Trivial`
/// and `Closure` aren't externally constructable; they live only at their
/// reserved slots via [`TRIVIAL_DESCRIPTOR`] / [`CLOSURE_DESCRIPTOR`].
/// The constructors validate the region size and check that each map ends
/// within that region. [`PointerMap`] construction enforces entry alignment,
/// ordering, and disjointness.
///
/// [`Self::inner`] exposes the internal variant for the runtime's GC and
/// verifier to dispatch on. The opacity guarantee is "external code can
/// only *construct* validated descriptors"; reading the variant is fine.
#[derive(Debug)]
pub struct ObjectDescriptor(ObjectDescriptorInner);

/// Variants of [`ObjectDescriptor`]. The runtime's GC and verifier match
/// on this via [`ObjectDescriptor::inner`].
#[derive(Debug)]
pub enum ObjectDescriptorInner {
    /// No internal heap references. GC copies the blob and moves on.
    Trivial,

    /// Closure object — fixed runtime layout shared by every closure.
    Closure,

    /// Vector whose elements may contain heap pointers at known offsets.
    Vector {
        /// Size of each element in bytes.
        /// The address of element `i` is `data_start + i * elem_size`.
        elem_size: u32,
        /// Pointer slots relative to the start of one vector element.
        elem_pointers: PointerMap,
    },

    /// Fixed-size struct allocated on the heap.
    Struct {
        /// Total payload size in bytes (excluding the object header).
        size: u32,
        /// Owned heap pointers relative to the start of the struct payload. Move
        /// forbids reference fields in stored structs.
        pointers: PointerMap,
    },

    /// Enum (tagged union) allocated on the heap.
    /// Data-region layout: [tag: u64(8)] [fields padded to max variant size]
    Enum {
        /// Total payload size in bytes (tag + max variant fields, excluding header).
        size: u32,
        /// `variant_pointers[tag]` locates pointer slots relative to
        /// `ENUM_DATA_OFFSET`, the start of the active variant's fields.
        variant_pointers: Vec<PointerMap>,
    },

    /// `ClosureCapturedData` object holding decoded values.
    ///
    /// Data-region layout: `[tag: u8 @ 0] [pad(3)] [values_size: u32 @ 4]
    /// [blob_size: u32 @ 8] [layout_id: u32 @ 12] [values @ 16] [blob]`.
    /// Pointer offsets start at the first captured value. The GC adds the 16-byte
    /// prefix when tracing the object.
    /// Pointer-free captures carry no `CapturedData` descriptor: they share
    /// `Trivial`.
    CapturedData {
        /// Pointer slots relative to the start of the captured values.
        pointers: PointerMap,
    },
}

impl ObjectDescriptor {
    /// Construct the reserved [`Trivial`](ObjectDescriptorInner::Trivial)
    /// descriptor. Producers install one of these at [`TRIVIAL_DESCRIPTOR_ID`].
    pub const fn trivial() -> Self {
        Self(ObjectDescriptorInner::Trivial)
    }

    /// Construct the reserved [`Closure`](ObjectDescriptorInner::Closure)
    /// descriptor. Producers install one of these at [`CLOSURE_DESCRIPTOR_ID`].
    pub const fn closure() -> Self {
        Self(ObjectDescriptorInner::Closure)
    }

    /// Construct the reserved pointer-vector descriptor: every element is a
    /// single 8-byte heap pointer. Producers install one of these at
    /// [`POINTER_VEC_DESCRIPTOR_ID`].
    ///
    /// Publishing a vector descriptor of this shape returns the reserved id
    /// instead of allocating a duplicate.
    pub fn pointer_vec() -> Self {
        Self(ObjectDescriptorInner::Vector {
            elem_size: 8,
            elem_pointers: PointerMap::from_slots(vec![0])
                .expect("a single slot at offset 0 is a valid map"),
        })
    }

    /// Construct a [`Vector`](ObjectDescriptorInner::Vector) descriptor.
    ///
    /// Returns `Err` if `elem_size` is zero or not a multiple of 8, or if
    /// `elem_pointers` is empty or extends past the end of one element.
    /// A vector without pointers uses the reserved `Trivial`
    /// descriptor instead.
    pub fn new_vector(elem_size: u32, elem_pointers: PointerMap) -> anyhow::Result<Self> {
        anyhow::ensure!(elem_size > 0, "Vector: elem_size must be > 0");
        anyhow::ensure!(
            !elem_pointers.is_empty(),
            "Vector: elem_pointers must be non-empty; pointer-free \
             vectors use the Trivial descriptor"
        );
        // An 8-byte-aligned stride keeps pointer slots aligned in every element.
        anyhow::ensure!(
            elem_size.is_multiple_of(8),
            "Vector: elem_size {} of an element with pointers is not a multiple of 8",
            elem_size
        );
        check_map_end("Vector::elem_pointers", &elem_pointers, elem_size)?;
        Ok(Self(ObjectDescriptorInner::Vector {
            elem_size,
            elem_pointers,
        }))
    }

    /// Construct a [`Struct`](ObjectDescriptorInner::Struct) descriptor.
    ///
    /// Returns `Err` if `size` is zero or `pointers.end()` exceeds `size`.
    pub fn new_struct(size: u32, pointers: PointerMap) -> anyhow::Result<Self> {
        anyhow::ensure!(size > 0, "Struct: size must be > 0");
        check_map_end("Struct::pointers", &pointers, size)?;
        Ok(Self(ObjectDescriptorInner::Struct { size, pointers }))
    }

    /// Construct an [`Enum`](ObjectDescriptorInner::Enum) descriptor.
    ///
    /// Returns `Err` if the payload cannot hold the 8-byte tag or a variant map
    /// extends past the remaining `size - 8` bytes.
    pub fn new_enum(size: u32, variant_pointers: Vec<PointerMap>) -> anyhow::Result<Self> {
        anyhow::ensure!(size > 0, "Enum: size must be > 0");
        // The 8-byte tag word lives at the start of the payload; variant
        // maps are relative to the data region after the tag, so they must
        // fit in `size - 8`.
        let variant_region = size.checked_sub(8).ok_or_else(|| {
            anyhow::anyhow!("Enum: size {} too small to hold the 8-byte tag", size)
        })?;
        for (variant, pointers) in variant_pointers.iter().enumerate() {
            anyhow::ensure!(
                pointers.end() <= variant_region,
                "Enum::variant_pointers[{}]: traced bytes end at {}, past the \
                 {}-byte variant region",
                variant,
                pointers.end(),
                variant_region
            );
        }
        Ok(Self(ObjectDescriptorInner::Enum {
            size,
            variant_pointers,
        }))
    }

    /// Construct a [`CapturedData`](ObjectDescriptorInner::CapturedData)
    /// descriptor. `values_size` is the size in bytes of the captured values,
    /// excluding the prefix and any trailing blob.
    ///
    /// Returns `Err` if `values_size` is zero or `pointers.end()` exceeds it.
    pub fn new_captured_data(values_size: u32, pointers: PointerMap) -> anyhow::Result<Self> {
        anyhow::ensure!(values_size > 0, "CapturedData: values_size must be > 0");
        check_map_end("CapturedData::pointers", &pointers, values_size)?;
        Ok(Self(ObjectDescriptorInner::CapturedData { pointers }))
    }

    /// Access the inner variant for pattern matching by the GC and
    /// verifier.
    pub fn inner(&self) -> &ObjectDescriptorInner {
        &self.0
    }
}

/// Reserved descriptor slot for [`ObjectDescriptorInner::Trivial`].
pub const TRIVIAL_DESCRIPTOR_ID: DescriptorId = DescriptorId(0);

/// Reserved descriptor slot for [`ObjectDescriptorInner::Closure`]. The
/// `PackClosure` micro-op uses this implicitly — it does not carry a
/// closure descriptor id of its own.
pub const CLOSURE_DESCRIPTOR_ID: DescriptorId = DescriptorId(1);

/// Reserved descriptor slot for a vector of bare heap pointers
/// (8-byte elements with a single pointer slot at offset 0).
pub const POINTER_VEC_DESCRIPTOR_ID: DescriptorId = DescriptorId(2);

/// Number of reserved descriptors that every provider exposes. User
/// descriptors are assigned ids starting at this value.
pub const RESERVED_DESCRIPTOR_COUNT: u32 = 3;

// ---------------------------------------------------------------------------
// DescriptorProvider
// ---------------------------------------------------------------------------

/// Per-id lookup of object descriptors.
///
/// # Invariant
///
/// For every [`DescriptorId`] referenced by a function the interpreter
/// could execute next, [`Self::descriptor`] must return `Some`.
/// The verifier checks this invariant up-front for the entry function.
pub trait DescriptorProvider {
    /// Returns the descriptor for `id`, or `None` if `id` is not a
    /// descriptor known to this provider.
    fn descriptor(&self, id: DescriptorId) -> Option<&ObjectDescriptor>;
}

// ---------------------------------------------------------------------------
// ObjectDescriptorTable — a simple in-memory provider for tests/benches
// ---------------------------------------------------------------------------

/// In-memory table of [`ObjectDescriptor`] entries, indexed by
/// [`DescriptorId`]. Suitable for tests, benches, and small standalone
/// programs that need a `DescriptorProvider` without going through the
/// global context.
///
/// The table starts with the two reserved entries (`Trivial` at id `0`,
/// `Closure` at id `1`); user descriptors are appended via [`Self::push`].
/// Each user descriptor is validated by its constructor before reaching
/// the table, so any `&ObjectDescriptorTable` is structurally well-formed
/// by construction.
#[derive(Debug)]
pub struct ObjectDescriptorTable {
    descriptors: Vec<ObjectDescriptor>,
}

// `len_without_is_empty`: the table always has the reserved entries, so
// `is_empty()` would be a tautological `false` — not worth providing.
#[allow(clippy::len_without_is_empty)]
impl ObjectDescriptorTable {
    /// Fresh table containing only the reserved entries.
    pub fn new() -> Self {
        Self {
            descriptors: vec![
                ObjectDescriptor::trivial(),
                ObjectDescriptor::closure(),
                ObjectDescriptor::pointer_vec(),
            ],
        }
    }

    /// Append a user descriptor and return its assigned [`DescriptorId`].
    pub fn push(&mut self, desc: ObjectDescriptor) -> DescriptorId {
        let id = DescriptorId(
            u32::try_from(self.descriptors.len())
                .expect("descriptor table length exceeds u32::MAX"),
        );
        self.descriptors.push(desc);
        id
    }

    /// Number of entries (always at least [`RESERVED_DESCRIPTOR_COUNT`]).
    pub fn len(&self) -> usize {
        self.descriptors.len()
    }
}

impl Default for ObjectDescriptorTable {
    fn default() -> Self {
        Self::new()
    }
}

impl DescriptorProvider for ObjectDescriptorTable {
    fn descriptor(&self, id: DescriptorId) -> Option<&ObjectDescriptor> {
        self.descriptors.get(id.as_usize())
    }
}

// ---------------------------------------------------------------------------
// DescriptorAndLayoutTables: both tables, for tests and benches
// ---------------------------------------------------------------------------

/// Pairs descriptors with the layout table used to build their pointer maps.
/// Outside the global context, the GC, deep copy, and well-formedness checker
/// use this table to resolve nested structs.
#[derive(Default)]
pub struct DescriptorAndLayoutTables {
    pub descriptors: ObjectDescriptorTable,
    pub layouts: ValueLayoutTable,
}

impl DescriptorProvider for DescriptorAndLayoutTables {
    fn descriptor(&self, id: DescriptorId) -> Option<&ObjectDescriptor> {
        self.descriptors.descriptor(id)
    }
}

impl LayoutProvider for DescriptorAndLayoutTables {
    fn layout(&self, id: LayoutId) -> Option<&ValueLayout> {
        self.layouts.layout(id)
    }

    fn layout_id(&self, ty: InternedType) -> Option<LayoutId> {
        self.layouts.layout_id(ty)
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Checks that the map fits in `region_size` bytes. A nested entry spans the
/// entire struct, including any bytes after its last pointer.
fn check_map_end(label: &str, pointers: &PointerMap, region_size: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        pointers.end() <= region_size,
        "{}: traced bytes end at {}, past the {}-byte region",
        label,
        pointers.end(),
        region_size
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slots(offsets: &[u32]) -> PointerMap {
        PointerMap::from_slots(offsets.to_vec()).unwrap()
    }

    #[test]
    fn new_has_reserved_entries() {
        let t = ObjectDescriptorTable::new();
        assert_eq!(t.len(), RESERVED_DESCRIPTOR_COUNT as usize);
        assert!(matches!(
            t.descriptor(TRIVIAL_DESCRIPTOR_ID).map(|d| d.inner()),
            Some(ObjectDescriptorInner::Trivial)
        ));
        assert!(matches!(
            t.descriptor(CLOSURE_DESCRIPTOR_ID).map(|d| d.inner()),
            Some(ObjectDescriptorInner::Closure)
        ));
        assert!(matches!(
            t.descriptor(POINTER_VEC_DESCRIPTOR_ID).map(|d| d.inner()),
            Some(ObjectDescriptorInner::Vector {
                elem_size: 8,
                elem_pointers,
            }) if elem_pointers.slots() == [0] && elem_pointers.nested().is_empty()
        ));
    }

    #[test]
    fn push_returns_increasing_ids() {
        let mut t = ObjectDescriptorTable::new();
        let a = t.push(ObjectDescriptor::new_vector(8, slots(&[0])).unwrap());
        let b = t.push(ObjectDescriptor::new_struct(16, PointerMap::empty()).unwrap());
        assert_eq!(a, DescriptorId(RESERVED_DESCRIPTOR_COUNT));
        assert_eq!(b, DescriptorId(RESERVED_DESCRIPTOR_COUNT + 1));
        assert_eq!(t.len(), RESERVED_DESCRIPTOR_COUNT as usize + 2);
    }

    fn err_msg<T>(r: anyhow::Result<T>) -> String {
        r.err().expect("expected Err").to_string()
    }

    // ----- Zero size -----

    #[test]
    fn vector_zero_elem_size_errors() {
        assert!(err_msg(ObjectDescriptor::new_vector(0, slots(&[0]))).contains("elem_size"));
    }

    #[test]
    fn struct_zero_size_errors() {
        assert!(
            err_msg(ObjectDescriptor::new_struct(0, PointerMap::empty())).contains("Struct: size")
        );
    }

    #[test]
    fn enum_zero_size_errors() {
        assert!(
            err_msg(ObjectDescriptor::new_enum(0, vec![PointerMap::empty()]))
                .contains("Enum: size")
        );
    }

    #[test]
    fn captured_data_zero_size_errors() {
        assert!(
            err_msg(ObjectDescriptor::new_captured_data(0, PointerMap::empty()))
                .contains("CapturedData: values_size")
        );
    }

    // ----- Region bounds -----

    #[test]
    fn struct_pointer_out_of_bounds_errors() {
        // A slot at 16 ends at 24, past a 16-byte struct.
        assert!(err_msg(ObjectDescriptor::new_struct(16, slots(&[16]))).contains("past the"));
    }

    #[test]
    fn struct_pointer_partially_out_of_bounds_errors() {
        // The slot at offset 16 extends four bytes past the 20-byte payload.
        // The constructor must reject it even though the allocator adds padding.
        assert!(err_msg(ObjectDescriptor::new_struct(20, slots(&[16]))).contains("past the"));
    }

    #[test]
    fn struct_pointer_ending_at_size_is_accepted() {
        assert!(ObjectDescriptor::new_struct(24, slots(&[8, 16])).is_ok());
    }

    #[test]
    fn vector_pointer_out_of_bounds_errors() {
        // A slot at 8 ends at 16, past an 8-byte element.
        assert!(err_msg(ObjectDescriptor::new_vector(8, slots(&[8]))).contains("past the"));
    }

    #[test]
    fn vector_elem_size_not_a_multiple_of_8_errors() {
        // A 12-byte stride misaligns the second element's pointer. A 16-byte
        // stride keeps it aligned.
        assert!(err_msg(ObjectDescriptor::new_vector(12, slots(&[0]))).contains("multiple of 8"));
        assert!(ObjectDescriptor::new_vector(16, slots(&[0])).is_ok());
    }

    #[test]
    fn vector_empty_pointer_map_errors() {
        // Pointer-free vectors are non-canonical as a Vector descriptor; they
        // use the reserved Trivial descriptor instead.
        assert!(
            err_msg(ObjectDescriptor::new_vector(8, PointerMap::empty())).contains("non-empty")
        );
    }

    // ----- Enum tag accounting -----

    #[test]
    fn enum_size_smaller_than_tag_errors() {
        assert!(
            err_msg(ObjectDescriptor::new_enum(4, vec![PointerMap::empty()]))
                .contains("8-byte tag")
        );
    }

    #[test]
    fn enum_variant_pointer_out_of_bounds_errors() {
        // The tag leaves 8 of the 16 bytes for variant data. The second
        // variant's pointer starts at offset 8, just outside that region.
        let message = err_msg(ObjectDescriptor::new_enum(16, vec![
            PointerMap::empty(),
            slots(&[8]),
        ]));
        assert!(message.contains("variant_pointers[1]"), "{message}");
        assert!(
            message.contains("past the 8-byte variant region"),
            "{message}"
        );
    }

    #[test]
    fn captured_data_pointer_out_of_bounds_errors() {
        // A slot at 8 ends at 16, past an 8-byte values region.
        assert!(err_msg(ObjectDescriptor::new_captured_data(8, slots(&[8]))).contains("past the"));
    }
}
