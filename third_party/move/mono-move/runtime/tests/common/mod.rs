// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Test helpers shared by the runtime integration tests.

use mono_move_core::{
    native::{NativeExtensions, NoNatives},
    Function, GasMeter, NoModuleProvider, NoResourceProvider, ResourceProvider,
};
use mono_move_global_context::GlobalContext;
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy};
use mono_move_runtime::{InterpreterContext, ProductionNativeRegistry};

/// Runs `f` with a fresh [`InterpreterContext`] over an empty module provider
/// and no natives, with `entry` checked for well-formedness. A fresh global context per call
/// keeps cached module and interned state from leaking between tests. `f`
/// receives `entry` at the context's lifetime, as `build_call` requires.
// Not every test binary that includes `common` uses the helper.
#[allow(dead_code)]
pub fn with_test_interpreter<R>(
    entry: &Function,
    gas_budget: u64,
    extensions: NativeExtensions,
    f: impl for<'guard> FnOnce(&mut InterpreterContext<'guard>, &'guard Function) -> R,
) -> R {
    with_test_interpreter_using(
        entry,
        GasMeter::new(gas_budget),
        &NoResourceProvider,
        extensions,
        f,
    )
}

/// [`with_test_interpreter`] with a given gas meter and resource provider.
#[allow(dead_code)]
pub fn with_test_interpreter_using<R>(
    entry: &Function,
    gas_meter: GasMeter,
    resource_provider: &dyn ResourceProvider,
    extensions: NativeExtensions,
    f: impl for<'guard> FnOnce(&mut InterpreterContext<'guard>, &'guard Function) -> R,
) -> R {
    let ctx = GlobalContext::with_num_execution_workers(1);
    let guard = ctx
        .try_execution_context(0)
        .expect("worker 0 arena is free in a fresh context");
    let natives = ProductionNativeRegistry::new();
    let loader = Loader::new_with_policy(
        &guard,
        &NoModuleProvider,
        LoadingPolicy::Lazy(LoweringPolicy::Lazy),
        &NoNatives,
    );
    mono_move_runtime::assert_function_well_formed(
        entry,
        &guard,
        &mono_move_core::types::EMPTY_LIST[..],
    );
    let mut interp = InterpreterContext::new(loader, gas_meter, resource_provider, &natives)
        .with_extensions(extensions);
    f(&mut interp, entry)
}

/// Builds an interned function reference for hand-built test functions.
#[macro_export]
macro_rules! program_func_ref {
    ($module:literal, $name:literal) => {{
        static MODULE_ID: ::mono_move_core::interner::ModuleId =
            ::mono_move_core::interner::ModuleId::new(
                ::move_core_types::account_address::AccountAddress::ONE,
                ::mono_move_alloc::GlobalArenaPtr::from_static($module),
            );
        static FUNC_REF: ::mono_move_core::interner::FunctionRef =
            ::mono_move_core::interner::FunctionRef {
                module_id: ::mono_move_alloc::GlobalArenaPtr::from_static(&MODULE_ID),
                func_name: ::mono_move_alloc::GlobalArenaPtr::from_static($name),
                ty_args: ::mono_move_core::types::EMPTY_TYPE_LIST,
            };
        ::mono_move_alloc::GlobalArenaPtr::from_static(&FUNC_REF)
    }};
}
