// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Integration tests for type interning and metadata resolution.

use mono_move_core::{
    native::NoNatives,
    types::{InternedType, EMPTY_TYPE_LIST},
    DescriptorProvider, Function, GasMeter, Interner, LayoutId, LayoutKind, LayoutProvider,
    MicroOp, ObjectDescriptorInner, OwnedPointers, PointerMap, PointerMapError,
};
use mono_move_global_context::{ExecutionGuard, GlobalContext};
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy, ModuleReadSet};
use mono_move_testsuite::InMemoryModuleProvider;
use move_binary_format::access::ModuleAccess;
use move_core_types::{account_address::AccountAddress, ident_str, identifier::Identifier};
use specializer::stackless_exec_ir::ModuleIR;

#[test]
fn test_basic_struct() {
    let modules = mono_move_testsuite::compile_move_source(
        r#"
module 0x1::a {
  struct A has drop { a: u8, b: bool }
  struct B has drop { a: u256, b: A, c: address }
  enum C has drop { V1 { a: A }, V2 { a: u8, b: B } }
  struct D has drop {
    a: bool,
    b: u8,
    c: u64,
    d: vector<u8>,
    e: u128,
    f: A,
    g: B,
    h: C,
  }

  public fun test(_x: D) {}
}
"#,
    )
    .expect("compilation failed");
    let mut module_provider = InMemoryModuleProvider::new();
    module_provider.add_modules(&modules);

    let ctx = GlobalContext::with_num_execution_workers(1);
    let guard = ctx.try_execution_context(0).unwrap();
    let loader = Loader::new_with_policy(
        &guard,
        &module_provider,
        LoadingPolicy::Lazy(LoweringPolicy::Eager),
        &NoNatives,
    );

    let mut read_set = ModuleReadSet::new();
    let mut gas_meter = GasMeter::with_max_budget();

    let id = guard.intern_address_name(&AccountAddress::ONE, ident_str!("a"));
    let ir = loader
        .load_module(&mut read_set, &mut gas_meter, id)
        .unwrap()
        .ir();

    let idx = ir
        .module
        .interned_nominal_type_def_idx(guard.identifier_of(ident_str!("B")))
        .unwrap();
    let ty = ir.module.interned_nominal_def_type_at(idx);
    let layout = guard.layout_by_ty(ty).unwrap();
    assert_eq!(layout.size, 72);
    assert_eq!(layout.align, 8);
    let LayoutKind::Struct { fields } = &layout.kind else {
        panic!("B: expected a struct layout");
    };
    let offsets = fields.iter().map(|f| f.offset).collect::<Vec<_>>();
    assert_eq!(offsets, vec![0, 32, 40]);

    let idx = ir
        .module
        .interned_nominal_type_def_idx(guard.identifier_of(ident_str!("D")))
        .unwrap();
    let ty = ir.module.interned_nominal_def_type_at(idx);
    let layout = guard.layout_by_ty(ty).unwrap();
    assert_eq!(layout.size, 128);
    assert_eq!(layout.align, 8);
    let LayoutKind::Struct { fields } = &layout.kind else {
        panic!("D: expected a struct layout");
    };
    let offsets = fields.iter().map(|f| f.offset).collect::<Vec<_>>();
    assert_eq!(offsets, vec![0, 1, 8, 16, 24, 40, 48, 120]);

    let idx = ir
        .module
        .interned_nominal_type_def_idx(guard.identifier_of(ident_str!("C")))
        .unwrap();
    let ty = ir.module.interned_nominal_def_type_at(idx);
    let layout = guard.layout_by_ty(ty).unwrap();
    assert_eq!(layout.size, 8);
    assert_eq!(layout.align, 8);
    assert!(matches!(layout.kind, LayoutKind::FrozenEnum { .. }));
}

/// Generates `0x1::chain` with `declarations` structs. `S0` has two `leaf` fields.
/// Each later struct holds two of its predecessor, ending at `Top`. `functions`
/// must define `probe`.
fn chain_source(declarations: usize, leaf: &str, functions: &str) -> String {
    let mut source = String::from("module 0x1::chain {\n");
    source += &format!("  struct S0 has copy, drop, store {{ a: {leaf}, b: {leaf} }}\n");
    for level in 1..declarations - 1 {
        let below = level - 1;
        source +=
            &format!("  struct S{level} has copy, drop, store {{ a: S{below}, b: S{below} }}\n");
    }
    let below = declarations - 2;
    source += &format!("  struct Top has copy, drop, key {{ a: S{below}, b: S{below} }}\n");
    source += functions;
    source += "}\n";
    source
}

/// Uses `Top` through `exists` without constructing a value.
const EXISTS_PROBE: &str = "  public fun probe(addr: address): bool { exists<Top>(addr) }\n";

/// On a branch not taken, holds `Top` in a local and copies one half of it. A copy of
/// all of `Top` would not fit on the stack for the longest chain.
const COPY_PROBE: &str = r#"
  fun keep<T>(_value: &T) {}
  public fun probe(addr: address): bool acquires Top {
    if (addr == @0x1) {
      let top = move_from<Top>(addr);
      let half = top.a;
      keep(&top);
      keep(&half);
    };
    false
  }
"#;

/// Compiles and loads `source` as `0x1::chain`, then runs `check` on the guard,
/// the module's IR and the loaded `probe`.
fn with_chain_module(source: &str, check: impl FnOnce(&ExecutionGuard<'_>, &ModuleIR, &Function)) {
    let modules = mono_move_testsuite::compile_move_source(source).expect("compilation failed");
    let mut module_provider = InMemoryModuleProvider::new();
    module_provider.add_modules(&modules);

    let ctx = GlobalContext::with_num_execution_workers(1);
    let guard = ctx.try_execution_context(0).unwrap();
    let loader = Loader::new_with_policy(
        &guard,
        &module_provider,
        LoadingPolicy::Lazy(LoweringPolicy::Eager),
        &NoNatives,
    );
    let mut read_set = ModuleReadSet::new();
    let mut gas_meter = GasMeter::with_max_budget();
    let id = guard.intern_address_name(&AccountAddress::ONE, ident_str!("chain"));
    let ir = loader
        .load_module(&mut read_set, &mut gas_meter, id)
        .unwrap()
        .ir();
    let probe_name = guard
        .intern_identifier(ident_str!("probe"))
        .into_global_arena_ptr();
    let probe = loader
        .load_function(
            &mut read_set,
            &mut gas_meter,
            id.into_global_arena_ptr(),
            probe_name,
            EMPTY_TYPE_LIST,
        )
        .unwrap();
    // SAFETY: the guard is alive, so the function is not reclaimed.
    check(&guard, ir, unsafe { probe.as_ref_unchecked() });
}

/// The type of struct `name` declared in `ir`.
fn struct_type(guard: &ExecutionGuard<'_>, ir: &ModuleIR, name: &str) -> InternedType {
    let name = Identifier::new(name).unwrap();
    let idx = ir
        .module
        .interned_nominal_type_def_idx(guard.identifier_of(&name))
        .unwrap();
    ir.module.interned_nominal_def_type_at(idx)
}

/// Names of the chain's structs, from `S0` to `Top`.
fn chain_names(declarations: usize) -> Vec<String> {
    (0..declarations - 1)
        .map(|level| format!("S{level}"))
        .chain(std::iter::once("Top".to_string()))
        .collect()
}

/// Appends to `out` the offset of every pointer in a value of layout `id` at
/// `base`, recursing into struct fields.
fn flatten_fields(guard: &ExecutionGuard<'_>, id: LayoutId, base: usize, out: &mut Vec<usize>) {
    let layout = guard.layout(id).unwrap();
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
                flatten_fields(guard, field.id, base + field.offset as usize, out);
            }
        },
    }
}

/// Checks that each chain struct's pointer map grows with its number of fields, not
/// with the number of pointers it contains.
#[test]
fn chain_pointer_maps_stay_small() {
    const DECLARATIONS: usize = 28;
    with_chain_module(
        &chain_source(DECLARATIONS, "vector<u8>", EXISTS_PROBE),
        |guard, ir, _| {
            for name in chain_names(DECLARATIONS) {
                let layout = guard.layout_by_ty(struct_type(guard, ir, &name)).unwrap();
                let LayoutKind::Struct { fields } = &layout.kind else {
                    panic!("{name}: expected a struct layout");
                };
                let pointers = fields.pointers();
                let map_size = 4 * pointers.slots().len() + 8 * pointers.nested().len();
                assert!(
                    map_size <= 8 * fields.len(),
                    "{name}: {map_size}-byte map for {} fields",
                    fields.len()
                );
            }
        },
    );
}

/// Checks that walking `Top`'s pointer map visits the same offsets as walking its
/// fields.
#[test]
fn chain_pointer_map_reads_every_slot() {
    const DECLARATIONS: usize = 16;
    with_chain_module(
        &chain_source(DECLARATIONS, "vector<u8>", EXISTS_PROBE),
        |guard, ir, _| {
            let top = guard.layout_id(struct_type(guard, ir, "Top")).unwrap();
            let LayoutKind::Struct { fields } = &guard.layout(top).unwrap().kind else {
                panic!("Top: expected a struct layout");
            };
            let mut visited = vec![];
            let mut pending = vec![];
            fields
                .pointers()
                .for_each_slot(guard, 0, &mut pending, |offset| {
                    visited.push(offset);
                    Ok::<_, PointerMapError>(())
                })
                .unwrap();
            assert_eq!(visited.len(), 1 << DECLARATIONS);
            visited.sort_unstable();

            let mut expected = vec![];
            flatten_fields(guard, top, 0, &mut expected);
            expected.sort_unstable();
            assert_eq!(visited, expected);
        },
    );
}

/// The offset and layout of each field of the struct layout `id`.
fn field_entries(guard: &ExecutionGuard<'_>, id: LayoutId) -> Vec<(u32, LayoutId)> {
    let LayoutKind::Struct { fields } = &guard.layout(id).unwrap().kind else {
        panic!("expected a struct layout");
    };
    fields
        .iter()
        .map(|field| (field.offset, field.id))
        .collect()
}

/// The offset and layout of each nested value of `pointers`.
fn nested_entries(pointers: &PointerMap) -> Vec<(u32, LayoutId)> {
    pointers
        .nested()
        .iter()
        .map(|value| (value.offset, value.layout))
        .collect()
}

/// Checks that `Top`'s descriptor refers to its two halves by field instead of listing
/// each pointer.
#[test]
fn chain_struct_descriptor_refers_to_its_halves() {
    with_chain_module(
        &chain_source(28, "vector<u8>", EXISTS_PROBE),
        |guard, ir, _| {
            let top = struct_type(guard, ir, "Top");
            let id = guard
                .struct_descriptor(top)
                .expect("lowering `exists<Top>` publishes a descriptor for Top");
            let Some(ObjectDescriptorInner::Struct { pointers, .. }) =
                guard.descriptor(id).map(|desc| desc.inner())
            else {
                panic!("Top: expected a struct descriptor");
            };
            assert!(pointers.slots().is_empty());
            let fields = field_entries(guard, guard.layout_id(top).unwrap());
            assert_eq!(fields.len(), 2);
            assert_eq!(nested_entries(pointers), fields);
        },
    );
}

/// With a `Top` local and a copy of its half, checks that the frame's pointer map grows
/// with the number of locals and refers to `Top` as a whole, and that the copy refers to
/// the half's two fields instead of listing each pointer.
#[test]
fn chain_frame_and_copy_maps_stay_small() {
    const DECLARATIONS: usize = 28;
    with_chain_module(
        &chain_source(DECLARATIONS, "vector<u8>", COPY_PROBE),
        |guard, ir, probe| {
            let map_size = |map: &PointerMap| 4 * map.slots().len() + 8 * map.nested().len();
            let probe_ir = ir
                .functions
                .iter()
                .flatten()
                .find(|func| ir.module.identifier_at(func.name_idx).as_str() == "probe")
                .expect("probe has IR");

            let frame_map = &probe.frame_layout.pointers;
            let home_slots = probe_ir.home_slot_types.len();
            assert!(
                map_size(frame_map) <= 8 * home_slots,
                "{}-byte frame map for {home_slots} home slots",
                map_size(frame_map)
            );
            let top = guard.layout_id(struct_type(guard, ir, "Top")).unwrap();
            assert!(frame_map.nested().iter().any(|value| value.layout == top));

            let copies = probe
                .code
                .ops()
                .iter()
                .filter_map(|op| {
                    if let MicroOp::DeepCopyHeapPtrs {
                        pointers: OwnedPointers::Map(pointers),
                        ..
                    } = op
                    {
                        Some(pointers)
                    } else {
                        None
                    }
                })
                .filter(|pointers| !pointers.nested().is_empty())
                .collect::<Vec<_>>();
            assert_eq!(copies.len(), 1, "one copy of `Top`'s half");
            let pointers = copies[0];
            assert!(
                map_size(pointers) <= 8 * 2,
                "{}-byte map",
                map_size(pointers)
            );
            assert!(pointers.slots().is_empty());
            let half = format!("S{}", DECLARATIONS - 2);
            let half = guard.layout_id(struct_type(guard, ir, &half)).unwrap();
            let fields = field_entries(guard, half);
            assert_eq!(fields.len(), 2);
            assert_eq!(nested_entries(pointers), fields);
        },
    );
}
