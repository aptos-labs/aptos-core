// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Test helpers shared by the runtime integration tests.

use mono_move_core::{
    native::{NativeExtensions, NoNatives},
    Function, GasMeter, NoModuleProvider, NoResourceProvider, PerturbConfig, ResourceProvider,
    VMResult,
};
use mono_move_global_context::{ExecutionGuard, GlobalContext};
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy};
use mono_move_runtime::{
    FinishMode, InterpreterContext, InterpreterOptions, ProductionNativeRegistry,
};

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
    let guard = test_guard(&ctx);
    run_on_guard(
        &guard,
        entry,
        gas_meter,
        resource_provider,
        extensions,
        InterpreterOptions::default(),
        f,
    )
}

/// [`with_test_interpreter`] with unlimited gas and no extensions, on a global
/// context that runs under `perturb`.
#[allow(dead_code)]
pub fn with_perturbed_test_interpreter<R>(
    entry: &Function,
    perturb: PerturbConfig,
    body: impl for<'guard> FnOnce(&mut InterpreterContext<'guard>, &'guard Function) -> R,
) -> R {
    with_perturbed_test_interpreter_sized(
        entry,
        perturb,
        InterpreterOptions::default().heap_size,
        body,
    )
}

/// Builds the entry function on the execution guard used by the test, so
/// `build_entry` can publish descriptors before the function is checked for
/// well-formedness.
#[allow(dead_code)]
pub fn with_perturbed_test_interpreter_built<R>(
    perturb: PerturbConfig,
    build_entry: impl FnOnce(&ExecutionGuard<'_>) -> Function,
    body: impl for<'guard> FnOnce(&mut InterpreterContext<'guard>, &'guard Function) -> R,
) -> R {
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    ctx.set_perturb_config(perturb);
    let guard = test_guard(&ctx);
    let entry = build_entry(&guard);
    run_on_guard(
        &guard,
        &entry,
        GasMeter::new(u64::MAX),
        &NoResourceProvider,
        NativeExtensions::new(),
        InterpreterOptions::default(),
        body,
    )
}

/// [`with_perturbed_test_interpreter_built`] that then finishes the session:
/// returns what `body` returns together with the result of
/// [`InterpreterContext::finish`], whose effects are dropped.
#[allow(dead_code)]
pub fn with_perturbed_test_interpreter_finished<R>(
    perturb: PerturbConfig,
    build_entry: impl FnOnce(&ExecutionGuard<'_>) -> Function,
    body: impl for<'guard> FnOnce(&mut InterpreterContext<'guard>, &'guard Function) -> R,
) -> (R, VMResult<()>) {
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    ctx.set_perturb_config(perturb);
    let guard = test_guard(&ctx);
    let entry = build_entry(&guard);
    build_on_guard(
        &guard,
        &entry,
        GasMeter::new(u64::MAX),
        &NoResourceProvider,
        NativeExtensions::new(),
        InterpreterOptions::default(),
        |mut interp, entry| {
            let result = body(&mut interp, entry);
            let finished = interp.finish(FinishMode::NoFeePass {
                creation_time_usecs: 0,
            });
            (result, finished.map(drop))
        },
    )
}

/// [`with_perturbed_test_interpreter`] with a heap of `heap_size` bytes.
#[allow(dead_code)]
pub fn with_perturbed_test_interpreter_sized<R>(
    entry: &Function,
    perturb: PerturbConfig,
    heap_size: usize,
    body: impl for<'guard> FnOnce(&mut InterpreterContext<'guard>, &'guard Function) -> R,
) -> R {
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    ctx.set_perturb_config(perturb);
    let guard = test_guard(&ctx);
    run_on_guard(
        &guard,
        entry,
        GasMeter::new(u64::MAX),
        &NoResourceProvider,
        NativeExtensions::new(),
        InterpreterOptions {
            heap_size,
            enable_debugging: false,
        },
        body,
    )
}

/// The execution guard of worker 0 of a fresh `ctx`.
fn test_guard(ctx: &GlobalContext) -> ExecutionGuard<'_> {
    ctx.try_execution_context(0)
        .expect("worker 0 arena is free in a fresh context")
}

/// Checks `entry` for well-formedness and runs `body` on `guard` with the
/// requested interpreter options and an empty module provider.
fn run_on_guard<R>(
    guard: &ExecutionGuard<'_>,
    entry: &Function,
    gas_meter: GasMeter,
    resource_provider: &dyn ResourceProvider,
    extensions: NativeExtensions,
    options: InterpreterOptions,
    body: impl for<'guard> FnOnce(&mut InterpreterContext<'guard>, &'guard Function) -> R,
) -> R {
    build_on_guard(
        guard,
        entry,
        gas_meter,
        resource_provider,
        extensions,
        options,
        |mut interp, entry| body(&mut interp, entry),
    )
}

/// [`run_on_guard`] with `body` taking the [`InterpreterContext`] by value, so
/// it can finish the session.
fn build_on_guard<R>(
    guard: &ExecutionGuard<'_>,
    entry: &Function,
    gas_meter: GasMeter,
    resource_provider: &dyn ResourceProvider,
    extensions: NativeExtensions,
    options: InterpreterOptions,
    body: impl for<'guard> FnOnce(InterpreterContext<'guard>, &'guard Function) -> R,
) -> R {
    let natives = ProductionNativeRegistry::new();
    let loader = Loader::new_with_policy(
        guard,
        &NoModuleProvider,
        LoadingPolicy::Lazy(LoweringPolicy::Lazy),
        &NoNatives,
    );
    mono_move_runtime::assert_function_well_formed(
        entry,
        guard,
        &mono_move_core::types::EMPTY_LIST[..],
    );
    let interp = InterpreterContext::new_with_options(
        loader,
        gas_meter,
        resource_provider,
        &natives,
        options,
    )
    .with_extensions(extensions);
    body(interp, entry)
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
