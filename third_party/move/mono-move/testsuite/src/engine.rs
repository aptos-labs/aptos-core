// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Reusable "compile → load → run" engine over the mono-move pipeline.

use crate::{
    compile::{compile, SourceKind},
    perturb,
    resource_provider::{storage_resource_provider, storage_with_default_features_for_test},
    InMemoryModuleProvider,
};
use anyhow::{anyhow, bail, Context, Error, Result};
use mono_move_core::{
    intern_type_tag,
    native::{NativeExtensions, NoNatives},
    storage::resource_provider::ResourceProvider,
    types::is_signer_or_signer_immut_ref,
    ExecutionErrorKind, Function, GasMeter, Interner, IntoExecutionError, VMInternalError,
    VMResult,
};
use mono_move_global_context::{ExecutionGuard, GlobalContext};
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy, ModuleReadSet};
use mono_move_natives::{make_all_test_natives, make_all_test_only_and_production_natives};
use mono_move_runtime::{
    CallBuilder, CompletedCall, FinishMode, InterpreterContext, InterpreterOptions,
    ProductionContextFamily, ProductionNativeRegistry, RuntimeStatus, SessionEffects,
};
use move_core_types::{
    account_address::AccountAddress, identifier::IdentStr, language_storage::TypeTag,
    vm_status::AbortLocation,
};
use specializer::ModuleIR;
use std::sync::LazyLock;
use thiserror::Error;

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

/// The call supplies the wrong number of signers or non-signer arguments.
#[derive(Debug, Error)]
pub enum PlacementError {
    #[error("the function has more signer parameters than the call has signers")]
    MissingSigner,
    #[error("the call has more signers than the function has signer parameters")]
    ExtraSigners,
    #[error("the function has more value parameters than the call has arguments")]
    MissingArgument,
    #[error("the call has more arguments than the function has value parameters")]
    ExtraArguments,
}

impl IntoExecutionError for PlacementError {
    fn kind(&self) -> ExecutionErrorKind {
        ExecutionErrorKind::InvariantViolation
    }
}

/// A loaded entry function bound to a live [`InterpreterContext`], ready to be
/// run one or more times. Each [`run`](Self::run) resets the context to a
/// clean state, reusing its stack and heap buffers.
pub struct MonoRunner<'guard> {
    interp: InterpreterContext<'guard>,
    function: &'guard Function,
    gc_count: Option<usize>,
}

impl<'guard> MonoRunner<'guard> {
    /// The loaded entry function, lowered.
    pub fn function(&self) -> &'guard Function {
        self.function
    }

    /// Number of collections in the latest run. Returns [`None`] before the first
    /// run or if the latest call failed before reaching [`CallBuilder::run`].
    pub fn gc_count(&self) -> Option<usize> {
        self.gc_count
    }

    /// Ends the session, returning the most recent run's side effects.
    pub fn finish(self) -> VMResult<SessionEffects> {
        // TODO(cleanup): tests have no `0x1::timestamp`, so the slots they
        // create are stamped with time 0.
        self.interp.finish(FinishMode::NoFeePass {
            creation_time_usecs: 0,
        })
    }

    /// Runs the function once and calls `extract_returns` on success.
    /// `signer` and `&signer` parameters consume `signers` in order. For each
    /// remaining parameter, `place_arg` receives the next index in `0..num_args`
    /// and must fill one slot.
    pub fn run<R>(
        &mut self,
        signers: &[AccountAddress],
        num_args: usize,
        place_arg: impl FnMut(&mut CallBuilder<'_, '_>, usize) -> VMResult<()>,
        extract_returns: impl FnOnce(&CompletedCall<'_, 'guard>) -> VMResult<R>,
    ) -> RunResult<R> {
        // Each run is its own transaction: a clean state with a full budget,
        // reusing the already-allocated stack and heap buffers.
        self.interp.reset_for_test(GAS_BUDGET);
        self.gc_count = None;
        let call = match build_call(
            &mut self.interp,
            self.function,
            signers,
            num_args,
            place_arg,
        ) {
            Ok(call) => call,
            Err(err) => return RunResult::Error(err),
        };
        let result = match call.run() {
            Err(err) => RunResult::Error(err.into()),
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
        self.gc_count = Some(self.interp.gc_count());
        result
    }

    /// Call an entry whose args are 8-byte words and that returns a single
    /// 8-byte word. Arguments and the result are raw bit patterns, which the
    /// caller reinterprets for signed types.
    pub fn call_words(&mut self, args: &[u64]) -> Result<u64> {
        match self.run(
            &[],
            args.len(),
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

/// Fills parameters in declaration order. Only non-signer parameters count
/// toward the index passed to `place_arg`.
fn build_call<'a, 'guard>(
    interp: &'a mut InterpreterContext<'guard>,
    function: &'guard Function,
    signers: &'a [AccountAddress],
    num_args: usize,
    mut place_arg: impl FnMut(&mut CallBuilder<'_, '_>, usize) -> VMResult<()>,
) -> VMResult<CallBuilder<'a, 'guard>> {
    let mut call = interp.build_call(function)?;
    let mut signers = signers.iter();
    let mut value_index: usize = 0;
    for &ty in &function.param_tys {
        if is_signer_or_signer_immut_ref(ty) {
            let signer = signers
                .next()
                .ok_or_else(|| VMInternalError::new(PlacementError::MissingSigner))?;
            call.signer(signer)?;
        } else {
            if value_index >= num_args {
                return Err(VMInternalError::new(PlacementError::MissingArgument));
            }
            place_arg(&mut call, value_index)?;
            value_index = value_index.saturating_add(1);
        }
    }
    if signers.next().is_some() {
        return Err(VMInternalError::new(PlacementError::ExtraSigners));
    }
    if value_index != num_args {
        return Err(VMInternalError::new(PlacementError::ExtraArguments));
    }
    Ok(call)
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
        &[],
        extensions,
        heap_size,
    )?;
    Ok(body(&mut runner))
}

/// Loads the function with `ty_args` and uses `resource_provider` for global
/// storage. The caller can [`finish`](MonoRunner::finish) the runner to
/// inspect the session's effects.
pub fn mono_runner<'a>(
    guard: &'a ExecutionGuard<'_>,
    module_provider: &'a InMemoryModuleProvider,
    resource_provider: &'a dyn ResourceProvider,
    address: AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    ty_args: &[TypeTag],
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
    let ty_args = ty_args
        .iter()
        .map(|tag| intern_type_tag(tag, guard))
        .collect::<Result<Vec<_>>>()
        .context("failed to intern the type arguments")?;
    let ty_args = guard.type_list_of(&ty_args);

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
    let function = match interp.load_function(id, func, ty_args) {
        Ok(function) => function,
        // Attached as the source rather than formatted in, so callers can
        // recover the typed error.
        Err(err) => return Err(Error::new(err).context("failed to load function")),
    };

    Ok(MonoRunner {
        interp,
        function,
        gc_count: None,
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
