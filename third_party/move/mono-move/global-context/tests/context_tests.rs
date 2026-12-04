// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Integration tests for acquiring execution or maintenance guards from global
//! context.

use mono_move_core::{
    types::{view_type, Type, U64_TY, U8_TY},
    value_layout::{U64_LAYOUT_ID, U8_LAYOUT_ID},
    Interner, LayoutProvider, NoLayout, ValueLayout, TRIVIAL_DESCRIPTOR_ID,
};
use mono_move_global_context::{ExecutionGuard, GlobalContext};
use move_core_types::{account_address::AccountAddress, ident_str};
use std::{
    sync::{Arc, Barrier},
    thread,
};

#[test]
fn test_contexts() {
    let mut ctx = GlobalContext::with_num_execution_workers(4);

    {
        let _guard = ctx.try_execution_context(0).unwrap();
    }
    {
        let _guard = ctx.maintenance_context();
    }
    {
        let _guard1 = ctx.try_execution_context(0).unwrap();
        let _guard2 = ctx.try_execution_context(1).unwrap();
        let _guard3 = ctx.try_execution_context(2).unwrap();
        let _guard4 = ctx.try_execution_context(3).unwrap();

        // Arena shard at 0 is already locked.
        assert!(ctx.try_execution_context(0).is_none())
    }
}

#[test]
fn test_concurrent_execution_contexts() {
    let num_threads = 4;

    let ctx = Arc::new(GlobalContext::with_num_execution_workers(num_threads));
    let ready = Arc::new(Barrier::new(num_threads));
    let holding = Arc::new(Barrier::new(num_threads));

    let handles: Vec<_> = (0..num_threads)
        .map(|worker_id| {
            let ctx: Arc<GlobalContext> = Arc::clone(&ctx);
            let ready = Arc::clone(&ready);
            let holding = Arc::clone(&holding);
            thread::spawn(move || {
                // Wait for all threads to be ready.
                ready.wait();

                // All threads should be able to acquire execution context simultaneously.
                let guard = ctx.try_execution_context(worker_id);

                // Hold every guard until all threads have one. Every worker must
                // reach this barrier even when acquisition fails, or the others
                // block here forever and the failure becomes a hang.
                holding.wait();
                guard.is_some()
            })
        })
        .collect();

    for handle in handles {
        assert!(
            handle.join().unwrap(),
            "worker could not acquire its context"
        );
    }
}

#[test]
fn test_block_execution_simulation() {
    let num_threads = 4;
    let mut ctx = Arc::new(GlobalContext::with_num_execution_workers(num_threads));

    for _ in 0..5 {
        // Execution phase: every worker holds its guard until all of them do.
        let holding = Arc::new(Barrier::new(num_threads));
        let handles: Vec<_> = (0..num_threads)
            .map(|worker_id| {
                let ctx: Arc<GlobalContext> = Arc::clone(&ctx);
                let holding = Arc::clone(&holding);
                thread::spawn(move || {
                    let guard = ctx.try_execution_context(worker_id);
                    // Reached even on failure; see `test_concurrent_execution_contexts`.
                    holding.wait();
                    guard.is_some()
                })
            })
            .collect();

        for handle in handles {
            assert!(
                handle.join().unwrap(),
                "worker could not acquire its context"
            );
        }

        // Maintenance phase: single thread with exclusive access.
        let ctx = Arc::get_mut(&mut ctx).unwrap();
        let _guard = ctx.maintenance_context();
    }
}

#[test]
fn test_global_arena_reset() {
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    // A fresh context already holds the framework symbols.
    let (base_identifiers, base_module_ids) = {
        let guard = ctx.maintenance_context();
        (
            guard.interned_identifiers_count(),
            guard.interned_module_ids_count(),
        )
    };

    {
        let guard = ctx.try_execution_context(0).unwrap();
        guard.intern_identifier(ident_str!("foo"));
        guard.intern_address_name(&AccountAddress::ZERO, ident_str!("bar"));
    }

    let mut guard = ctx.maintenance_context();
    assert_eq!(guard.interned_identifiers_count(), base_identifiers + 2);
    assert_eq!(guard.interned_module_ids_count(), base_module_ids + 1);

    // A reset starts the interner over and reinterns only the framework symbols.
    guard.reset_arena_pool();
    assert_eq!(guard.interned_identifiers_count(), base_identifiers);
    assert_eq!(guard.interned_module_ids_count(), base_module_ids);
}

/// The framework symbols are installed on a fresh context and again after a
/// reset, and agree with what interning the names yields.
#[test]
fn test_framework_symbols_installed_and_reinstalled() {
    fn check(guard: &ExecutionGuard<'_>) {
        let symbols = guard.framework_symbols();
        assert_eq!(
            symbols.object,
            guard.module_id_of(&AccountAddress::ONE, ident_str!("object"))
        );
        assert_eq!(
            symbols.object_struct,
            guard.identifier_of(ident_str!("Object"))
        );
        let Type::Nominal {
            module_id, name, ..
        } = view_type(symbols.object_core)
        else {
            panic!("ObjectCore is a nominal type");
        };
        assert_eq!(*module_id, symbols.object);
        assert_eq!(*name, guard.identifier_of(ident_str!("ObjectCore")));
    }

    let mut ctx = GlobalContext::with_num_execution_workers(1);
    check(&ctx.try_execution_context(0).unwrap());
    ctx.maintenance_context().reset_arena_pool();
    check(&ctx.try_execution_context(0).unwrap());
}

/// A preinstalled value is read by every guard until the arenas are reset.
#[test]
fn test_preinstalled_values() {
    struct Symbols(mono_move_core::interner::InternedIdentifier);

    let mut ctx = GlobalContext::with_num_execution_workers(1);
    let foo = ctx
        .try_execution_context(0)
        .unwrap()
        .identifier_of(ident_str!("foo"));
    ctx.preinstall(Symbols(foo));
    {
        let guard = ctx.try_execution_context(0).unwrap();
        assert_eq!(guard.preinstalled::<Symbols>().unwrap().0, foo);
    }

    // The framework symbols are preinstalled too, and survive the reset.
    let mut guard = ctx.maintenance_context();
    assert_eq!(guard.preinstalled_count(), 2);
    guard.reset_arena_pool();
    assert_eq!(guard.preinstalled_count(), 1);
}

#[test]
fn test_preinstalled_value_missing() {
    struct Missing;

    let ctx = GlobalContext::with_num_execution_workers(1);
    let guard = ctx.try_execution_context(0).unwrap();
    assert!(guard.preinstalled::<Missing>().is_none());
}

/// Publishes a layout and a too-large record for the same type, in both orders.
/// Checks that each publish call and `layout_id` return the first record.
#[test]
fn test_first_layout_record_is_kept() {
    let ctx = GlobalContext::with_num_execution_workers(1);
    let guard = ctx.try_execution_context(0).unwrap();

    let sized_first = guard.vector_of(U8_TY);
    let layout = ValueLayout::vector(sized_first, U8_LAYOUT_ID, TRIVIAL_DESCRIPTOR_ID);
    let sized_id = guard.publish_layout(layout).unwrap();
    assert_eq!(guard.publish_too_large(sized_first), Ok(sized_id));
    assert_eq!(guard.layout_id(sized_first), Ok(sized_id));

    let too_large_first = guard.vector_of(U64_TY);
    let layout = ValueLayout::vector(too_large_first, U64_LAYOUT_ID, TRIVIAL_DESCRIPTOR_ID);
    assert_eq!(
        guard.publish_too_large(too_large_first),
        Err(NoLayout::TooLarge)
    );
    assert_eq!(guard.publish_layout(layout), Err(NoLayout::TooLarge));
    assert_eq!(guard.layout_id(too_large_first), Err(NoLayout::TooLarge));
}
