// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Reusable "compile → load → run" engine over the mono-move pipeline.

use crate::{
    compile::{compile, SourceKind},
    perturb,
    resource_provider::{storage_resource_provider, storage_with_default_features_for_test},
    InMemoryModuleProvider,
};
use anyhow::{anyhow, bail, Error, Result};
use mono_move_core::{
    native::{NativeExtensions, NoNatives},
    storage::resource_provider::ResourceProvider,
    types::{is_signer_or_signer_immut_ref, EMPTY_TYPE_LIST},
    Function, GasMeter, VMInternalError, VMResult,
};
use mono_move_global_context::{ExecutionGuard, GlobalContext};
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy, ModuleReadSet};
use mono_move_natives::{make_all_test_natives, make_all_test_only_and_production_natives};
use mono_move_runtime::{
    CallBuilder, CompletedCall, InterpreterContext, InterpreterOptions, ProductionContextFamily,
    ProductionNativeRegistry, RuntimeStatus, SessionEffects,
};
use move_core_types::{
    account_address::AccountAddress, identifier::IdentStr, vm_status::AbortLocation,
};
use specializer::ModuleIR;
use std::sync::LazyLock;

/// Gas budget for engine runs. Effectively unbounded.
const GAS_BUDGET: u64 = u64::MAX;

/// Outcome of a single interpreter run.
pub enum RunResult<R> {
    /// The function returned a value of type `R`.
    Success(R),
    /// The function aborted with this code and optional message.
    Aborted {
        code: u64,
        message: Option<String>,
        location: AbortLocation,
    },
    /// An internal VM error.
    Error(VMInternalError),
}

/// A loaded entry function bound to a live [`InterpreterContext`], ready to be
/// run one or more times. Each [`run`](Self::run) resets the context to a
/// clean state, reusing its stack and heap buffers.
pub struct MonoRunner<'guard> {
    interp: InterpreterContext<'guard>,
    function: &'guard Function,
    /// Number of garbage collections the most recent [`run`](Self::run)
    /// performed.
    gc_count: usize,
}

impl<'guard> MonoRunner<'guard> {
    /// The loaded entry function, lowered.
    pub fn function(&self) -> &'guard Function {
        self.function
    }

    /// Number of garbage collections the most recent [`run`](Self::run) ran.
    pub fn gc_count(&self) -> usize {
        self.gc_count
    }

    /// Ends the session, returning the most recent run's side effects.
    pub fn finish(self) -> VMResult<SessionEffects> {
        self.interp.finish()
    }

    /// Run the entry function once, filling its parameters in order: signer
    /// parameters from `signers`, every other from `place_arg` called with
    /// the argument's index. On success `extract_returns` reads the results.
    pub fn run<R>(
        &mut self,
        signers: &[AccountAddress],
        place_arg: impl FnMut(&mut CallBuilder<'_, '_>, usize) -> VMResult<()>,
        extract_returns: impl FnOnce(&CompletedCall<'_, 'guard>) -> VMResult<R>,
    ) -> RunResult<R> {
        // Each run is its own transaction: a clean state with a full budget,
        // reusing the already-allocated stack and heap buffers.
        self.interp.reset_for_test(GAS_BUDGET);
        let result = match place_and_run(&mut self.interp, self.function, signers, place_arg) {
            Err(err) => RunResult::Error(err),
            Ok(call) => match call.status().clone() {
                RuntimeStatus::Success => match extract_returns(&call) {
                    Ok(value) => RunResult::Success(value),
                    Err(err) => RunResult::Error(err),
                },
                RuntimeStatus::Aborted {
                    code,
                    message,
                    location,
                    ..
                } => RunResult::Aborted {
                    code,
                    message,
                    location,
                },
            },
        };
        self.gc_count = self.interp.gc_count();
        result
    }

    /// Call an entry whose args are 8-byte words and that returns a single
    /// 8-byte word. Arguments and the result are raw bit patterns, which the
    /// caller reinterprets for signed types.
    pub fn call_words(&mut self, args: &[u64]) -> Result<u64> {
        match self.run(
            &[],
            |call, index| call.arg(&args[index]),
            |call| Ok(call.interpreter().root_result_u64_for_test()),
        ) {
            RunResult::Success(value) => Ok(value),
            RunResult::Aborted { code, message, .. } => match message {
                Some(message) => bail!("aborted: code {} ({})", code, message),
                None => bail!("aborted: code {}", code),
            },
            RunResult::Error(err) => bail!("vm error: {}", err),
        }
    }
}

/// Builds and runs a call to `function`, filling signer parameters from
/// `signers` and passing each remaining argument index to `place_arg`.
fn place_and_run<'a, 'guard>(
    interp: &'a mut InterpreterContext<'guard>,
    function: &'guard Function,
    signers: &'a [AccountAddress],
    mut place_arg: impl FnMut(&mut CallBuilder<'_, '_>, usize) -> VMResult<()>,
) -> VMResult<CompletedCall<'a, 'guard>> {
    let mut call = interp.build_call(function)?;
    let mut placed_signers = 0;
    for (index, &ty) in function.param_tys.iter().enumerate() {
        if is_signer_or_signer_immut_ref(ty) {
            let buf = signers
                .get(placed_signers)
                .expect("a signer per signer parameter");
            call.signer(buf)?;
            placed_signers += 1;
        } else {
            place_arg(&mut call, index - placed_signers)?;
        }
    }
    assert_eq!(
        placed_signers,
        signers.len(),
        "more signers than signer parameters"
    );
    Ok(call.run()?)
}

/// Build the native registry mono-move executes against: the synthetic test
/// natives plus the real production natives.
pub fn build_natives() -> &'static ProductionNativeRegistry {
    &ALL_NATIVES
}

static ALL_NATIVES: LazyLock<ProductionNativeRegistry> = LazyLock::new(|| {
    let mut natives = make_all_test_natives::<ProductionContextFamily>();
    natives.extend(make_all_test_only_and_production_natives::<
        ProductionContextFamily,
    >());
    ProductionNativeRegistry::with_natives(natives)
});

/// Build the loader/native/interpreter stack over an existing guard and module
/// provider, install `extensions`, load `address::module_name::function_name`,
/// and hand a [`MonoRunner`] to `body`. `heap_size` sizes the interpreter heap
/// (`None` for the default); a small size makes GC-pressure tests trigger
/// collections.
pub fn with_mono_function<'guard, 'ctx, R>(
    guard: &'guard ExecutionGuard<'ctx>,
    module_provider: &'guard InMemoryModuleProvider,
    address: AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    extensions: NativeExtensions,
    heap_size: Option<usize>,
    body: impl FnOnce(&mut MonoRunner<'_>) -> R,
) -> Result<R> {
    // Framework code gates features on `exists<Features>(@std)`, so the
    // resource has to be there for those paths to run at all.
    let storage = storage_with_default_features_for_test();
    let resource_provider = storage_resource_provider(guard, &storage);
    let mut runner = mono_runner(
        guard,
        module_provider,
        &resource_provider,
        address,
        module_name,
        function_name,
        extensions,
        heap_size,
    )?;
    Ok(body(&mut runner))
}

/// Like [`with_mono_function`], but reads global storage from
/// `resource_provider` and returns the runner, so the caller can
/// [`finish`](MonoRunner::finish) it and inspect the session's effects.
pub fn mono_runner<'a>(
    guard: &'a ExecutionGuard<'_>,
    module_provider: &'a InMemoryModuleProvider,
    resource_provider: &'a dyn ResourceProvider,
    address: AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    extensions: NativeExtensions,
    heap_size: Option<usize>,
) -> Result<MonoRunner<'a>> {
    let natives = build_natives();

    let loader = Loader::new_with_policy(
        guard,
        module_provider,
        LoadingPolicy::Lazy(LoweringPolicy::Lazy),
        natives,
    );

    let id = guard
        .intern_address_name(&address, module_name)
        .into_global_arena_ptr();
    let func = guard
        .intern_identifier(function_name)
        .into_global_arena_ptr();

    // Debug mode matches V1, whose debug natives the `testing` feature enables.
    let mut options = InterpreterOptions {
        enable_debugging: true,
        ..InterpreterOptions::default()
    };
    if let Some(n) = heap_size {
        options.heap_size = n;
    }
    let mut interp = InterpreterContext::new_with_options(
        loader,
        GasMeter::new(GAS_BUDGET),
        resource_provider,
        natives,
        options,
    )
    .with_extensions(extensions);
    let function = match interp.load_function(id, func, EMPTY_TYPE_LIST) {
        Ok(function) => function,
        // Attached as the source rather than formatted in, so callers can
        // recover the typed error.
        Err(err) => return Err(Error::new(err).context("failed to load function")),
    };

    Ok(MonoRunner {
        interp,
        function,
        gc_count: 0,
    })
}

/// Compile `source`, load `0x1::module_name`, and hand its IR to `body`
/// alongside the live execution guard.
///
/// `R` must not contain an `InternedType`: those are arena pointers that
/// dangle once the guard is dropped.
pub fn with_loaded_module<R>(
    source: &str,
    module_name: &IdentStr,
    body: impl FnOnce(&ExecutionGuard, &ModuleIR) -> R,
) -> Result<R> {
    let modules = compile(source, SourceKind::Move)?;
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    ctx.set_perturb_config(perturb::resolve(None)?);
    let guard = ctx
        .try_execution_context(0)
        .ok_or_else(|| anyhow!("failed to acquire execution guard 0"))?;
    let mut module_provider = InMemoryModuleProvider::new();
    module_provider.add_modules(&modules);

    let loader = Loader::new_with_policy(
        &guard,
        &module_provider,
        LoadingPolicy::Lazy(LoweringPolicy::Eager),
        &NoNatives,
    );
    let mut read_set = ModuleReadSet::new();
    let mut gas_meter = GasMeter::with_max_budget();
    let id = guard.intern_address_name(&AccountAddress::ONE, module_name);
    let module_ir = loader.load_module(&mut read_set, &mut gas_meter, id)?.ir();
    Ok(body(&guard, module_ir))
}

/// Compiles or assembles `source` and loads `address::module_name::function_name`
/// in a fresh [`GlobalContext`] with its own module provider. Passes a
/// [`MonoRunner`] to `body`. Like [`with_loaded_module`], this uses the harness's
/// `MONO_PERTURB` default.
pub fn with_loaded_mono_function<R>(
    source: &str,
    kind: SourceKind,
    address: AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    body: impl FnOnce(&mut MonoRunner<'_>) -> R,
) -> Result<R> {
    let modules = compile(source, kind)?;
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    ctx.set_perturb_config(perturb::resolve(None)?);
    let guard = ctx
        .try_execution_context(0)
        .ok_or_else(|| anyhow!("failed to acquire execution guard 0"))?;
    let mut module_provider = InMemoryModuleProvider::new();
    module_provider.add_modules(&modules);
    with_mono_function(
        &guard,
        &module_provider,
        address,
        module_name,
        function_name,
        NativeExtensions::new(),
        None,
        body,
    )
}
