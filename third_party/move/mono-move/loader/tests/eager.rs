// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Integration tests for the Lazy loading + Eager lowering policy (EL).
//!
//! EL preloads MS(M), the union of every function in M's struct-layout
//! closure (excluding M itself). Lowering itself stays per-call in
//! `load_function`.

use mono_move_core::{native::NoNatives, types::EMPTY_TYPE_LIST, GasMeter, LayoutLimitError};
use mono_move_global_context::GlobalContext;
use mono_move_loader::{
    Loader, LoadingPolicy, LoweringPolicy, ModuleRead, ModuleReadSet, ModuleState,
};
use mono_move_testsuite::InMemoryModuleProvider;
use move_core_types::{account_address::AccountAddress, ident_str, language_storage::ModuleId};

// Modeled on the EL example in `loader/DESIGN.md` §3.
//
// `a::mk` takes a `B` parameter and returns an `A`. The walker visits
// home-slot and return types, so it reaches A → B (via A's `x: B`
// field) → C (via B's `x: C` field). Module `d` is defined but no
// function in `a` references it, so it must not appear in MS(a).
const TEST_SOURCE: &str = r#"
module 0x1::c {
    struct C has drop { x: u64 }
}
module 0x1::b {
    use 0x1::c::C;
    struct B has drop { x: C, y: u64 }
}
module 0x1::a {
    use 0x1::b::B;
    struct A has drop { x: B, y: u64 }
    public fun mk(_b: B): A { abort 0 }
}
module 0x1::d {
    struct D has drop { x: bool }
}
"#;

#[test]
fn load_eager_preloads_struct_closure() {
    let modules =
        mono_move_testsuite::compile_move_source(TEST_SOURCE).expect("compilation failed");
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

    let id_a = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("a").to_owned(),
    ));
    let id_b = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("b").to_owned(),
    ));
    let id_c = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("c").to_owned(),
    ));
    let id_d = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("d").to_owned(),
    ));

    let mut read_set = ModuleReadSet::new();
    let mut gas = GasMeter::with_max_budget();
    let before = gas.balance();
    let exec = loader.load_module(&mut read_set, &mut gas, id_a).unwrap();
    let charged = before - gas.balance();

    // a + b + c are in the read-set; d (unreached) is not.
    assert_eq!(read_set.len(), 3, "expected {{a, b, c}} in read-set");
    assert!(read_set.get(id_a).is_some(), "a must be in read-set");
    assert!(read_set.get(id_b).is_some(), "b must be in read-set");
    assert!(read_set.get(id_c).is_some(), "c must be in read-set");
    assert!(
        read_set.get(id_d).is_none(),
        "d must NOT be in read-set (unreached by a's functions)"
    );

    // a's stored MS holds {a, b, c}: filled MS entries include self
    // (ModuleMandatoryDependencies invariant 4, DESIGN.md §3).
    assert_eq!(
        exec.mandatory_dependencies().slots().len(),
        3,
        "expected MS(a) to be {{a, b, c}}"
    );

    // Gas charged equals cost(a) + cost(b) + cost(c).
    let cost_a = exec.cost();
    let cost_b = read_set.get(id_b).unwrap().cost_for_test();
    let cost_c = read_set.get(id_c).unwrap().cost_for_test();
    assert_eq!(
        charged,
        cost_a + cost_b + cost_c,
        "EL must charge bodies of a, b, c exactly once"
    );
}

// Module whose only function uses primitives. The lowering walker visits
// no struct fields, so without seeding self the MS would be empty and
// mark_ready_for_lowering would bail.
const PRIMITIVE_ONLY_SOURCE: &str = r#"
module 0x1::p {
    public fun f(x: u64): u64 { x + 1 }
}
"#;

#[test]
fn load_eager_primitive_only_module_includes_self() {
    let modules = mono_move_testsuite::compile_move_source(PRIMITIVE_ONLY_SOURCE)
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

    let id_p = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("p").to_owned(),
    ));

    let mut read_set = ModuleReadSet::new();
    let mut gas = GasMeter::with_max_budget();
    let exec = loader.load_module(&mut read_set, &mut gas, id_p).unwrap();

    assert_eq!(read_set.len(), 1);
    assert_eq!(
        exec.mandatory_dependencies().slots().len(),
        1,
        "MS must always include self even without struct refs"
    );
}

#[test]
fn load_eager_cache_hit_reproduces_state() {
    let modules =
        mono_move_testsuite::compile_move_source(TEST_SOURCE).expect("compilation failed");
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

    let id_a = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("a").to_owned(),
    ));

    // Prime the cache.
    let mut rs1 = ModuleReadSet::new();
    let mut g1 = GasMeter::with_max_budget();
    let before1 = g1.balance();
    loader.load_module(&mut rs1, &mut g1, id_a).unwrap();
    let cost_first = before1 - g1.balance();

    // Cache hit on a fresh read-set must recreate the same shape:
    // same total charged, same number of read-set entries.
    let mut rs2 = ModuleReadSet::new();
    let mut g2 = GasMeter::with_max_budget();
    let before2 = g2.balance();
    loader.load_module(&mut rs2, &mut g2, id_a).unwrap();
    let cost_second = before2 - g2.balance();

    assert_eq!(cost_first, cost_second);
    assert_eq!(rs1.len(), rs2.len());
    assert_eq!(rs2.len(), 3);
}

const SIDE_LOAD_SOURCE: &str = r#"
module 0x1::b {
    struct S has drop { x: u64 }
    public fun g(): u64 { 42 }
}
module 0x1::a {
    use 0x1::b::S;
    public fun f(_s: S): u64 { 1 }
}
"#;

#[test]
fn load_eager_promotes_side_loaded_metered_module_on_function_call() {
    let modules =
        mono_move_testsuite::compile_move_source(SIDE_LOAD_SOURCE).expect("compilation failed");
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

    let id_a_key = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("a").to_owned(),
    ));
    let id_b_key = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("b").to_owned(),
    ));
    let id_a = id_a_key.into_global_arena_ptr();
    let id_b = id_b_key.into_global_arena_ptr();
    let name_f = guard
        .intern_identifier(ident_str!("f"))
        .into_global_arena_ptr();
    let name_g = guard
        .intern_identifier(ident_str!("g"))
        .into_global_arena_ptr();

    let mut read_set = ModuleReadSet::new();
    let mut gas = GasMeter::with_max_budget();

    // `a::f` takes `b::S`, so MS(a) side-loads `b` for its layout only. `b`
    // stays metered: its own mandatory set is not computed yet.
    loader
        .load_function(&mut read_set, &mut gas, id_a, name_f, EMPTY_TYPE_LIST)
        .expect("load_function(a::f) must succeed");
    assert!(matches!(
        read_set.get(id_b_key),
        Some(ModuleRead::Loaded {
            state: ModuleState::Metered,
            ..
        })
    ));

    // Calling into `b` must promote it to ready for lowering.
    loader
        .load_function(&mut read_set, &mut gas, id_b, name_g, EMPTY_TYPE_LIST)
        .expect("load_function(b::g) must promote b");
    assert!(matches!(
        read_set.get(id_b_key),
        Some(ModuleRead::Loaded {
            state: ModuleState::ReadyForLowering,
            ..
        })
    ));
    assert!(matches!(
        read_set.get(id_a_key),
        Some(ModuleRead::Loaded {
            state: ModuleState::ReadyForLowering,
            ..
        })
    ));
}

const TOO_LARGE_TYPE_SOURCE: &str = r#"
module 0x1::big {
    struct S0 { f0: u256, f1: u256, f2: u256, f3: u256, f4: u256, f5: u256, f6: u256, f7: u256 }
    struct S1 { f0: S0, f1: S0, f2: S0, f3: S0, f4: S0, f5: S0, f6: S0, f7: S0 }
    struct S2 { f0: S1, f1: S1, f2: S1, f3: S1, f4: S1, f5: S1, f6: S1, f7: S1 }
    struct S3 { f0: S2, f1: S2, f2: S2, f3: S2, f4: S2, f5: S2, f6: S2, f7: S2 }
    struct S4 { f0: S3, f1: S3, f2: S3, f3: S3, f4: S3, f5: S3, f6: S3, f7: S3 }
    struct S5 { f0: S4, f1: S4, f2: S4, f3: S4, f4: S4, f5: S4, f6: S4, f7: S4 }
    struct S6 { f0: S5, f1: S5, f2: S5, f3: S5, f4: S5, f5: S5, f6: S5, f7: S5 }
    struct S7 { f0: S6, f1: S6, f2: S6, f3: S6, f4: S6, f5: S6, f6: S6, f7: S6 }
    struct S8 { f0: S7, f1: S7, f2: S7, f3: S7, f4: S7, f5: S7, f6: S7, f7: S7 }

    public fun read_field(value: &S8): u256 {
        value.f7.f7.f7.f7.f7.f7.f7.f7.f7
    }

    public fun add_one(x: u64): u64 { x + 1 }
}
"#;

#[test]
fn load_eager_module_with_too_large_type() {
    let modules = mono_move_testsuite::compile_move_source(TOO_LARGE_TYPE_SOURCE)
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

    let id_big_key = guard.intern_module_id(&ModuleId::new(
        AccountAddress::ONE,
        ident_str!("big").to_owned(),
    ));
    let id_big = id_big_key.into_global_arena_ptr();
    let name_read_field = guard
        .intern_identifier(ident_str!("read_field"))
        .into_global_arena_ptr();
    let name_add_one = guard
        .intern_identifier(ident_str!("add_one"))
        .into_global_arena_ptr();

    let mut read_set = ModuleReadSet::new();
    let mut gas = GasMeter::with_max_budget();
    loader
        .load_module(&mut read_set, &mut gas, id_big_key)
        .expect("load_module(big) must succeed");

    loader
        .load_function(
            &mut read_set,
            &mut gas,
            id_big,
            name_add_one,
            EMPTY_TYPE_LIST,
        )
        .expect("load_function(big::add_one) must succeed");

    let err = loader
        .load_function(
            &mut read_set,
            &mut gas,
            id_big,
            name_read_field,
            EMPTY_TYPE_LIST,
        )
        .err()
        .expect("load_function(big::read_field) must fail");
    assert!(
        matches!(
            err.downcast_ref::<LayoutLimitError>(),
            Some(LayoutLimitError::TypeTooLarge)
        ),
        "expected the type limit error, got: {err}"
    );
}
