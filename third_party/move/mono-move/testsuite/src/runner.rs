// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Executes parsed test steps against both MoveVM and mono-move, producing
//! normalized output for comparison.

use crate::{
    compile::{compile, compile_move_path, compile_move_stdlib, SourceKind},
    engine::RunResult,
    extensions::{
        seed_extensions, test_user_transaction_context, TEST_CHAIN_ID, TEST_SCRIPT_HASH,
        TEST_SESSION_COUNTER, TEST_STATE_BYTES, TEST_STATE_ITEMS, TEST_TXN_HASH,
    },
    matcher::check_output,
    parser::{Check, PrintSection, Step},
    perturb, print_sections,
    resource_provider::{features_blob, storage_resource_provider},
    transactional_session::resource_changes,
    InMemoryModuleProvider,
};
use anyhow::{anyhow, bail};
use aptos_framework_natives::{
    cryptography::{algebra::AlgebraContext, ristretto255_point::NativeRistrettoPointContext},
    event::NativeEventContext,
    object::NativeObjectContext,
    randomness::RandomnessContext,
    state_storage::NativeStateStorageContext,
    transaction_context::NativeTransactionContext,
};
use aptos_gas_schedule::{MiscGasParameters, NativeGasParameters, LATEST_GAS_FEATURE_VERSION};
use aptos_types::{
    contract_event::ContractEvent,
    on_chain_config::{Features, OnChainConfig, TimedFeaturesBuilder},
    state_store::{
        errors::StateViewError, state_key::StateKey, state_storage_usage::StateStorageUsage,
        StateViewId,
    },
};
use aptos_vm::natives::aptos_natives;
use aptos_vm_types::resolver::StateStorageView;
use mono_move_core::{
    native::NativeExtensions, run_with_limit_rule, BytecodeOffset, PerturbConfig, ResourceLimit,
    VMInternalError,
};
use mono_move_global_context::{ExecutionGuard, GlobalContext};
use mono_move_loader::LoaderError;
use mono_move_natives::EventStore;
use mono_move_output::{
    to_contract_events_from_store,
    v1_error::{self, resource_limit, V1Equivalent, V1ErrorInfo},
};
use move_binary_format::{errors::Location, file_format::FunctionDefinitionIndex, CompiledModule};
use move_core_types::{
    account_address::AccountAddress,
    effects::{ChangeSet, Op},
    identifier::IdentStr,
    int256::{I256, U256},
    language_storage::{ModuleId, TypeTag},
    value::MoveValue,
    vm_status::{AbortLocation, StatusCode},
};
use move_vm_runtime::{
    data_cache::{MoveVmDataCacheAdapter, TransactionDataCache},
    module_traversal::{TraversalContext, TraversalStorage},
    move_vm::MoveVM,
    native_extensions::NativeContextExtensions,
    native_functions::NativeFunctionTable,
    AsUnsyncModuleStorage, InstantiatedFunctionLoader, LazyLoader, LegacyLoaderConfig,
    RuntimeEnvironment, WithRuntimeEnvironment,
};
use move_vm_test_utils::InMemoryStorage;
use move_vm_types::{gas::UnmeteredGasMeter, loaded_data::runtime_types::Type};
use std::{collections::BTreeSet, fmt, path::Path, sync::OnceLock};

/// Execution output from a VM as a normalized display string.
pub(crate) struct Output {
    pub(crate) display: String,
    pub(crate) parity: ParityOutcome,
}

/// A step's failure in the form `CHECK-ERROR-PARITY` compares, or why there is
/// nothing to compare.
pub(crate) enum ParityOutcome {
    /// The step failed, and the failure can be stated in V1 terms.
    Comparable(V1Failure),
    /// The step failed, but the error has no V1 mapping to state it through.
    Unmappable,
    /// The step ended in a Move abort, which carries no VM error to state.
    Aborted,
    /// The step did not fail.
    NoFailure,
}

impl Output {
    fn success(display: String) -> Self {
        Self {
            display,
            parity: ParityOutcome::NoFailure,
        }
    }

    fn aborted(display: String) -> Self {
        Self {
            display,
            parity: ParityOutcome::Aborted,
        }
    }
}

/// A failure stated in V1 terms for `CHECK-ERROR-PARITY`.
pub(crate) struct V1Failure {
    /// The status, sub-status, and message.
    pub(crate) failure: String,
    /// The error location. [`None`] where MonoMove attributes the failure
    /// differently by design, so the directive does not compare it.
    pub(crate) location: Option<String>,
}

impl V1Failure {
    /// Whether `self` (MonoMove's failure) agrees with `expected` (V1's). The
    /// location is compared only when both sides state one.
    pub(crate) fn agrees_with(&self, expected: &Self) -> bool {
        self.failure == expected.failure
            && match (&self.location, &expected.location) {
                (Some(actual), Some(expected)) => actual == expected,
                (None, _) | (_, None) => true,
            }
    }
}

impl fmt::Display for V1Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} | ", self.failure)?;
        match &self.location {
            Some(location) => write!(formatter, "{}", location),
            None => write!(formatter, "location not compared"),
        }
    }
}

/// Renders a failure's V1 status, sub-status, and message.
fn render_v1_failure(status: StatusCode, sub_status: Option<u64>, message: Option<&str>) -> String {
    format!(
        "{:?} | sub-status {} | {}",
        status,
        sub_status.map_or_else(|| "none".to_string(), |sub| sub.to_string()),
        message.unwrap_or("no message"),
    )
}

/// Renders a failure's V1 error location and faulting instruction.
fn render_v1_location(
    location: &Location,
    offset: Option<(FunctionDefinitionIndex, BytecodeOffset)>,
) -> String {
    format!(
        "in {} at {}",
        render_error_location(location),
        offset.map_or_else(
            || "no offset".to_string(),
            |(def_idx, code_offset)| format!("function {} offset {}", def_idx.0, code_offset)
        ),
    )
}

/// Renders an error location as `undefined`, `script`, or a module ID.
fn render_error_location(location: &Location) -> String {
    match location {
        Location::Undefined => "undefined".to_string(),
        Location::Script => "script".to_string(),
        Location::Module(module_id) => render_module_location(module_id),
    }
}

/// MonoMove's failure in V1 terms, when it can be stated in them at all.
/// A failure that cannot be stated, including one that was never located, is
/// not comparable with V1's.
fn describe_v2_error_as_v1(err: &VMInternalError) -> ParityOutcome {
    let v1_info = match v1_error::describe(err) {
        V1Equivalent::Described(v1_info) => v1_info,
        V1Equivalent::Verbatim(error) => V1ErrorInfo::verbatim(error),
        V1Equivalent::NoV1Failure | V1Equivalent::V1StatusUnknown => {
            return ParityOutcome::Unmappable
        },
    };
    if !v1_info.message.is_comparable() || !v1_info.sub_status.is_comparable() {
        return ParityOutcome::Unmappable;
    }
    let location = if err.downcast_ref::<LoaderError>().is_some() {
        // Attributed differently by design, see `V1Failure::location`.
        None
    } else {
        // A missing location attachment is not equivalent to V1's explicit
        // `Location::Undefined` and cannot be compared as agreement.
        let Some(location) = err.location() else {
            return ParityOutcome::Unmappable;
        };
        let (location, offset) = v1_error::v1_location(Some(location));
        Some(render_v1_location(&location, offset))
    };
    ParityOutcome::Comparable(V1Failure {
        failure: render_v1_failure(
            v1_info.status,
            v1_info.sub_status.known(),
            v1_info.message.text(),
        ),
        location,
    })
}

/// A [`StateStorageView`] over empty storage that serves a fixed usage, for
/// exercising the legacy `state_storage` native in the differential tests.
//
// TODO(testing): replace with a real state view if tests need natives that read actual
// stored state.
struct MockEmptyStateStorage {
    usage: StateStorageUsage,
}

impl StateStorageView for MockEmptyStateStorage {
    type Key = StateKey;

    fn id(&self) -> StateViewId {
        StateViewId::Miscellaneous
    }

    fn read_state_value(&self, _state_key: &StateKey) -> Result<(), StateViewError> {
        Ok(())
    }

    fn get_usage(&self) -> Result<StateStorageUsage, StateViewError> {
        Ok(self.usage)
    }
}

/// Normalized rendering of one emitted event, used to diff the two VMs' events.
/// `creator`/`seq` are `Some` only for handle (V1) events.
fn render_event(
    creator: Option<AccountAddress>,
    seq: Option<u64>,
    type_str: &str,
    blob: &[u8],
) -> String {
    match (creator, seq) {
        (Some(creator), Some(seq)) => format!(
            "handle creator={} seq={} {} {}",
            creator.to_hex_literal(),
            seq,
            type_str,
            render_bytes(blob),
        ),
        _ => format!("module {} {}", type_str, render_bytes(blob)),
    }
}

/// Combines return values, rendered events, and rendered writes into the
/// normalized output string that `CHECK` directives match against: a
/// `results:` segment when the call returns values, an `events:` segment when
/// it emits events, and a `writes:` segment when the step renders its writes,
/// joined by ` | `. A void, event-free call that does not render its writes
/// renders as `results:`.
fn render_execution_output(vals: &[String], events: &[String], writes: Option<&str>) -> String {
    let mut segments = Vec::new();
    if !vals.is_empty() {
        segments.push(format!("results: {}", vals.join(", ")));
    }
    if !events.is_empty() {
        segments.push(format!("events: {}", events.join("; ")));
    }
    if let Some(writes) = writes {
        segments.push(format!("writes: {}", writes));
    }
    if segments.is_empty() {
        return "results:".to_string();
    }
    segments.join(" | ")
}

/// Renders a committing step's output, with its writes as `writes: none`, a
/// list of writes, or `writes: error: <message>` when they could not be
/// collected. Returns the writes to commit, which are `None` on an error.
fn render_with_writes(
    vals: &[String],
    events: &[String],
    writes: Result<ChangeSet, String>,
) -> (String, Option<ChangeSet>) {
    match writes {
        Ok(changes) => {
            let rendered = render_writes(&changes);
            let segment = if rendered.is_empty() {
                "none".to_string()
            } else {
                rendered.join("; ")
            };
            (
                render_execution_output(vals, events, Some(&segment)),
                Some(changes),
            )
        },
        Err(err) => (
            render_execution_output(vals, events, Some(&format!("error: {}", err))),
            None,
        ),
    }
}

/// Renders a change set's resource writes, ordered by address and then type,
/// for cross-VM comparison.
fn render_writes(changes: &ChangeSet) -> Vec<String> {
    changes
        .resources()
        .map(|(address, tag, op)| {
            let at = format!(
                "{} at {}",
                tag.to_canonical_string(),
                address.to_hex_literal()
            );
            match op {
                Op::New(bytes) => format!("create {} {}", at, render_bytes(bytes)),
                Op::Modify(bytes) => format!("modify {} {}", at, render_bytes(bytes)),
                Op::Delete => format!("delete {}", at),
            }
        })
        .collect()
}

/// Renders the events emitted into the V1 VM's [`NativeEventContext`], in
/// emission order, for cross-VM comparison.
pub fn finalize_events_v1(extensions: &NativeContextExtensions) -> Vec<String> {
    render_contract_events(extensions.get::<NativeEventContext>().events_iter())
}

/// Renders materialized events into the normalized form used for cross-VM
/// comparison.
fn render_contract_events<'a>(events: impl IntoIterator<Item = &'a ContractEvent>) -> Vec<String> {
    events
        .into_iter()
        .map(|event| {
            let type_str = event.type_tag().to_canonical_string();
            match event {
                ContractEvent::V1(e) => render_event(
                    Some(e.key().get_creator_address()),
                    Some(e.sequence_number()),
                    &type_str,
                    e.event_data(),
                ),
                ContractEvent::V2(_) => render_event(None, None, &type_str, event.event_data()),
            }
        })
        .collect()
}

/// Serializes and renders the events recorded in mono-move's [`EventStore`], in
/// emission order, for cross-VM comparison. `layouts` (the guard's published
/// layouts) resolves the event types.
///
/// # Safety
///
/// Every allocation reachable through the event data must remain live, and
/// `layouts` must be the matching execution guard. No GC may run during
/// serialization.
pub unsafe fn finalize_events_v2(
    extensions: &NativeExtensions,
    layouts: &ExecutionGuard<'_>,
) -> Vec<String> {
    let store = extensions
        .get::<EventStore>()
        .expect("event store installed");
    // SAFETY: forwarded from this function's contract.
    let events = unsafe { to_contract_events_from_store(&store, layouts) }
        .expect("events materialize into ContractEvents");
    render_contract_events(&events)
}

/// Run all steps in a differential test, checking both VMs produce matching
/// output. If any `Publish` step requested `--print(...)` sections, the
/// rendered snapshot is verified against (or written to with `UPBL=1`) a
/// `.exp` baseline alongside `test_path`.
pub fn run_test(steps: Vec<Step>, kind: SourceKind, test_path: &Path) -> anyhow::Result<()> {
    // Validate the process-wide default before running any steps.
    perturb::resolve(None)?;
    let mut ctx = GlobalContext::with_num_execution_workers(1);
    // Printing has a context of its own, made on the first print and never
    // perturbed, so what a step prints does not depend on how earlier steps
    // ran. It is dropped only when a step replaces a module an earlier step
    // published, so prints keep the descriptor ids earlier prints assigned.
    let mut print_ctx = None;
    // Modules the steps of this test published, excluding the prelude, which
    // is never printed.
    let mut published = BTreeSet::new();

    let runtime_env = RuntimeEnvironment::new(v1_native_table());
    let mut storage = InMemoryStorage::new_with_runtime_environment(runtime_env);
    let mut module_provider = InMemoryModuleProvider::new();
    let mut snapshot = String::new();

    // Publish the Move stdlib into both VMs so tests can call real stdlib
    // natives.
    for module in prelude_modules() {
        let mut blob = vec![];
        module.serialize(&mut blob).expect("module serializes");
        storage.add_module_bytes(module.self_addr(), module.self_name(), blob.into());
        module_provider.add_module(module);
    }
    storage.publish_or_overwrite_resource(
        AccountAddress::ONE,
        Features::struct_tag(),
        features_blob(),
    );

    for step in steps {
        match step {
            Step::Publish { sources, print } => {
                let modules = compile(&sources, kind)?;
                let mut replaces_published = false;
                for module in &modules {
                    replaces_published |= !published.insert(module.self_id());

                    // V1 path.
                    let mut blob = vec![];
                    module
                        .serialize(&mut blob)
                        .map_err(|err| anyhow!("Failed to serialize module: {}", err))?;
                    // Directly insert into in-memory storage rather than going
                    // through the full publishing workflow (compatibility checks,
                    // etc.) — sufficient for differential testing.
                    storage.add_module_bytes(module.self_addr(), module.self_name(), blob.into());

                    // V2 path: stage the bytes; the loader builds executables
                    // lazily on first dispatch.
                    module_provider.add_module(module);
                }
                // A later step must not run code an earlier step loaded from
                // a module this step replaced.
                ctx.maintenance_context().reset_arena_pool();
                // A later print must not lower against types an earlier print
                // loaded from a module this step replaced.
                if replaces_published {
                    print_ctx = None;
                }

                if !print.is_empty() {
                    if matches!(kind, SourceKind::Masm) && print.contains(&PrintSection::Bytecode) {
                        bail!(
                            "`bytecode` is not a valid print section for .masm inputs — \
                             the bytecode is the input"
                        );
                    }
                    let guard = print_ctx
                        .get_or_insert_with(|| GlobalContext::with_num_execution_workers(1))
                        .try_execution_context(0)
                        .expect("the harness holds no other print guard");
                    snapshot.push_str(&print_sections::render(&guard, &modules, &print)?);
                }
            },
            Step::Execute {
                address,
                module_name,
                function_name,
                args,
                heap_size,
                perturb: perturb_spec,
                commit,
                checks,
            } => {
                let step_perturb = perturb::resolve(perturb_spec.as_deref())?;

                // Run only the VM(s) a step actually checks (via `CHECK-V1` /
                // `CHECK-V2`). This lets a step assert just one side — needed for
                // natives one VM cannot run (e.g. `aggregator_v2`, which the
                // V1 harness installs no extension for and would panic on).
                // `CHECK-GC-COUNT` inspects the V2 collector, so it also needs V2.
                // `CHECK-ERROR-PARITY` compares the two, so it needs both.
                let needs_v1 = checks
                    .iter()
                    .any(|c| matches!(c, Check::V1(..) | Check::ErrorParity));
                let needs_v2 = checks
                    .iter()
                    .any(|c| matches!(c, Check::V2(..) | Check::GcCount(..) | Check::ErrorParity));

                let v1 = needs_v1.then(|| {
                    execute_function_v1(
                        &storage,
                        &address,
                        &module_name,
                        &function_name,
                        &args,
                        commit,
                    )
                });

                let v2 = needs_v2.then(|| {
                    // V2 needs the arg/return kinds. Reuse V1's if it ran,
                    // otherwise load the function (without running it) to size them.
                    let (param_kinds, return_kinds) = match &v1 {
                        Some(v1) => (v1.param_kinds.clone(), v1.return_kinds.clone()),
                        None => load_signature_v1(&storage, &address, &module_name, &function_name),
                    };
                    assert_eq!(
                        param_kinds.len(),
                        args.len(),
                        "function requires a different number of arguments"
                    );
                    // Both attempts see the same storage. The harness commits writes only
                    // after checking the selected result.
                    run_with_limit_rule(
                        step_perturb,
                        |config| {
                            ctx.set_perturb_config(config);
                            let guard = ctx
                                .try_execution_context(0)
                                .expect("the harness holds no other execution guard");
                            execute_function_v2(
                                &guard,
                                &module_provider,
                                &storage,
                                &address,
                                &module_name,
                                &function_name,
                                &args,
                                &param_kinds,
                                &return_kinds,
                                heap_size,
                                commit,
                            )
                        },
                        |v2| v2.resource_limit,
                    )
                });

                let (v2_output, v2_changes, v2_gc_count) = match v2 {
                    Some(v2) => (v2.output, v2.changes, v2.gc_count),
                    None => (Output::success(String::new()), None, 0),
                };
                // V1 is the reference: when it ran, its writes are the ones
                // kept, even if it made none (e.g. it aborted).
                let (v1_output, changes) = match v1 {
                    Some(v1) => (v1.output, v1.changes),
                    None => (Output::success(String::new()), v2_changes),
                };
                let (checks, v2_must_not_fail) = applicable_checks(checks, step_perturb);
                check_output(&checks, &v1_output, &v2_output, v2_gc_count)?;
                if v2_must_not_fail && v2_failed(&v2_output) {
                    bail!(
                        "execute {}::{}::{}: CHECK-GC-COUNT, its only V2 check, does not apply \
                         under perturbation `{}`, and the V2 run failed: {}",
                        address.to_hex_literal(),
                        module_name,
                        function_name,
                        step_perturb,
                        v2_output.display,
                    );
                }
                if let Some(changes) = changes {
                    storage
                        .apply(changes)
                        .map_err(|err| anyhow!("failed to commit the step's writes: {}", err))?;
                }
            },
        }
    }

    if !snapshot.is_empty() {
        let baseline = test_path.with_extension("exp");
        move_prover_test_utils::baseline_test::verify_or_update_baseline(&baseline, &snapshot)?;
    }

    Ok(())
}

/// Filters the step's checks and returns whether V2 must complete without a VM
/// error. Forced GC and skipped passes can change collection counts, so they
/// disable `CHECK-GC-COUNT`. If that removes the last V2 check, the harness
/// still requires success or a Move abort.
fn applicable_checks(checks: Vec<Check>, perturb: PerturbConfig) -> (Vec<Check>, bool) {
    if !perturb.gc_before_alloc() && !ResourceLimit::Heap.moved_by(perturb) {
        return (checks, false);
    }
    let checks_v2 = |check: &Check| match check {
        Check::V2(..) | Check::GcCount(..) | Check::ErrorParity => true,
        Check::V1(..) => false,
    };
    let checked_v2 = checks.iter().any(checks_v2);
    let applicable: Vec<Check> = checks
        .into_iter()
        .filter(|check| !matches!(check, Check::GcCount(..)))
        .collect();
    let still_checks_v2 = applicable.iter().any(checks_v2);
    (applicable, checked_v2 && !still_checks_v2)
}

/// Whether a V2 run ended in a VM error.
fn v2_failed(v2: &Output) -> bool {
    match v2.parity {
        ParityOutcome::Comparable(_) | ParityOutcome::Unmappable => true,
        ParityOutcome::Aborted | ParityOutcome::NoFailure => false,
    }
}

/// Native table for the V1 VM. This includes both the real Aptos production
/// natives and some toy ones for tests.
fn v1_native_table() -> NativeFunctionTable {
    let mut table = aptos_natives(
        LATEST_GAS_FEATURE_VERSION,
        NativeGasParameters::zeros(),
        MiscGasParameters::zeros(),
        TimedFeaturesBuilder::enable_all().build(),
        Features::default(),
    );
    // The toy natives take precedence over any same-name production native, so
    // both VMs run the same implementation in the comparison.
    let overrides = crate::v1_test_natives::make_all_v1_test_natives();
    table.retain(|(addr, module, fun, _)| {
        !overrides.iter().any(|(o_addr, o_module, o_fun, _)| {
            addr == o_addr && module == o_module && fun == o_fun
        })
    });
    table.extend(overrides);
    table
}

/// The prelude every differential test publishes before its own modules:
/// the Move stdlib plus the `test_utils` library.
fn prelude_modules() -> impl Iterator<Item = &'static CompiledModule> {
    stdlib_modules().iter().chain(test_utils_modules())
}

/// The compiled Move stdlib, compiled once and shared across tests.
fn stdlib_modules() -> &'static [CompiledModule] {
    static STDLIB: OnceLock<Vec<CompiledModule>> = OnceLock::new();
    STDLIB.get_or_init(|| compile_move_stdlib().expect("Move stdlib compiles"))
}

fn test_utils_modules() -> &'static [CompiledModule] {
    static TEST_UTILS: OnceLock<Vec<CompiledModule>> = OnceLock::new();
    TEST_UTILS.get_or_init(|| {
        compile_move_path(Path::new(crate::compile::TEST_UTILS_PATH))
            .expect("test_utils library compiles")
    })
}

/// Output of V1 execution, plus the parameter and return types so V2 can
/// place args and read its result region with matching widths.
struct V1Output {
    output: Output,
    /// The writes to commit: present when the step commits and succeeded.
    changes: Option<ChangeSet>,
    param_kinds: Vec<PrimitiveKind>,
    return_kinds: Vec<PrimitiveKind>,
}

/// Maps a function's parameter and return types to [`PrimitiveKind`]s. Panics on
/// any non-primitive type — the harness only supports primitive args/returns.
fn primitive_kinds(
    param_tys: &[Type],
    return_tys: &[Type],
    env: &RuntimeEnvironment,
) -> (Vec<PrimitiveKind>, Vec<PrimitiveKind>) {
    let param_kinds = param_tys
        .iter()
        .map(|ty| {
            PrimitiveKind::from_type(ty).expect("Only primitive argument types are supported")
        })
        .collect::<Vec<_>>();
    let return_kinds = return_tys
        .iter()
        .map(|ty| PrimitiveKind::from_return_type(ty, env))
        .collect::<Vec<_>>();
    (param_kinds, return_kinds)
}

/// Loads a function via the V1 VM and returns its parameter and return
/// kinds, without executing it. Used to size the V2 arg/return regions when the V1
/// VM is skipped for a step (no `CHECK-V1`/shared checks).
fn load_signature_v1(
    storage: &InMemoryStorage,
    address: &AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
) -> (Vec<PrimitiveKind>, Vec<PrimitiveKind>) {
    let mut gas_meter = UnmeteredGasMeter;
    let traversal_storage = TraversalStorage::new();
    let mut traversal_context = TraversalContext::new(&traversal_storage);
    let module_storage = storage.as_unsync_module_storage();
    let loader = LazyLoader::new(&module_storage);

    let function = match loader.load_instantiated_function(
        &LegacyLoaderConfig::unmetered(),
        &mut gas_meter,
        &mut traversal_context,
        &ModuleId::new(*address, module_name.to_owned()),
        function_name,
        &[],
    ) {
        Ok(function) => function,
        Err(err) => panic!("Failed to load function: {}", err),
    };

    primitive_kinds(
        function.param_tys(),
        function.return_tys(),
        module_storage.runtime_environment(),
    )
}

/// Execute a function via the V1 VM and returns normalized output.
fn execute_function_v1(
    storage: &InMemoryStorage,
    address: &AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    args: &[String],
    commit: bool,
) -> V1Output {
    let mut gas_meter = UnmeteredGasMeter;

    let traversal_storage = TraversalStorage::new();
    let mut traversal_context = TraversalContext::new(&traversal_storage);

    let module_storage = storage.as_unsync_module_storage();
    let loader = LazyLoader::new(&module_storage);

    let function = match loader.load_instantiated_function(
        &LegacyLoaderConfig::unmetered(),
        &mut gas_meter,
        &mut traversal_context,
        &ModuleId::new(*address, module_name.to_owned()),
        function_name,
        // TODO(completeness): support type arguments.
        &[],
    ) {
        Ok(function) => function,
        Err(err) => {
            // For testing purposes, loading function should always succeed.
            panic!("Failed to load function: {}", err)
        },
    };

    if function.param_tys().len() != args.len() {
        panic!("Function requires a different number of arguments");
    }
    let (param_kinds, return_kinds) = primitive_kinds(
        function.param_tys(),
        function.return_tys(),
        module_storage.runtime_environment(),
    );
    let serialized_args = param_kinds
        .iter()
        .zip(args.iter())
        .map(|(kind, arg)| kind.to_move_value(arg).simple_serialize().unwrap())
        .collect::<Vec<_>>();

    // Seed the native extensions with the same fixed inputs as the mono-move
    // side, so extension-backed natives produce matching output.
    let state_storage_view = MockEmptyStateStorage {
        usage: StateStorageUsage::new(TEST_STATE_ITEMS as usize, TEST_STATE_BYTES as usize),
    };
    let mut extensions = NativeContextExtensions::default();
    extensions.add(NativeTransactionContext::new(
        TEST_TXN_HASH.to_vec(),
        TEST_SCRIPT_HASH.to_vec(),
        TEST_CHAIN_ID,
        Some(test_user_transaction_context()),
        TEST_SESSION_COUNTER,
    ));
    extensions.add(NativeObjectContext::default());
    extensions.add(NativeStateStorageContext::new(&state_storage_view));
    extensions.add(NativeEventContext::default());
    extensions.add(NativeRistrettoPointContext::new());
    extensions.add(AlgebraContext::new());
    let mut randomness = RandomnessContext::new();
    randomness.mark_unbiasable();
    extensions.add(randomness);

    let mut data_cache = TransactionDataCache::empty();
    let result = MoveVM::execute_loaded_function(
        function,
        serialized_args,
        &mut MoveVmDataCacheAdapter::new(&mut data_cache, storage, &loader),
        &mut gas_meter,
        &mut traversal_context,
        &mut extensions,
        &loader,
    );
    let mut changes = None;
    let output = match result {
        Ok(result) => {
            let vals = result
                .return_values
                .iter()
                .zip(return_kinds.iter())
                .map(|((bytes, _layout), kind)| kind.render_bcs(bytes))
                .collect::<Vec<_>>();
            let events = finalize_events_v1(&extensions);
            if commit {
                let writes = data_cache
                    .into_effects(&module_storage)
                    .map_err(|err| err.to_string());
                let (display, change_set) = render_with_writes(&vals, &events, writes);
                changes = change_set;
                Output::success(display)
            } else {
                Output::success(render_execution_output(&vals, &events, None))
            }
        },
        Err(err) if err.major_status() == StatusCode::ABORTED => {
            let code = err.sub_status().unwrap();
            Output::aborted(render_abort(
                code,
                err.message().map(String::as_str),
                &render_error_location(err.location()),
            ))
        },
        // V1 is the reference, so its own failure is the expected value.
        Err(err) => Output {
            display: format!("error: {}", err),
            parity: ParityOutcome::Comparable(V1Failure {
                failure: render_v1_failure(
                    err.major_status(),
                    err.sub_status(),
                    err.message().map(String::as_str),
                ),
                location: Some(render_v1_location(
                    err.location(),
                    // The V1 interpreter records only the failing instruction's offset, so
                    // `offsets` is empty or a single entry. So using `last()`.
                    err.offsets().last().copied(),
                )),
            }),
        },
    };
    V1Output {
        output,
        changes,
        param_kinds,
        return_kinds,
    }
}

/// Output of a MonoMove execution.
struct V2Output {
    output: Output,
    /// The writes to commit: present when the step commits and succeeded.
    changes: Option<ChangeSet>,
    /// Number of garbage collections that ran (for `CHECK-GC-COUNT`).
    gc_count: usize,
    /// The resource limit the run failed at, if any.
    resource_limit: Option<ResourceLimit>,
}

/// Executes a function via MonoMove VM over `storage`.
fn execute_function_v2(
    guard: &ExecutionGuard<'_>,
    module_provider: &InMemoryModuleProvider,
    storage: &InMemoryStorage,
    address: &AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    args: &[String],
    arg_kinds: &[PrimitiveKind],
    return_kinds: &[PrimitiveKind],
    heap_size: Option<usize>,
    commit: bool,
) -> V2Output {
    // For differential tests, treat transaction as a user transaction.
    let extensions = seed_extensions(true);
    let resource_provider = storage_resource_provider(guard, storage);

    // Run through the shared pipeline engine. Argument placement and result
    // reading mirror mono-move's frame slot layout.
    let mut gc_count = 0;
    let mut changes = None;
    let outcome = crate::engine::mono_runner(
        guard,
        module_provider,
        &resource_provider,
        *address,
        module_name,
        function_name,
        extensions,
        heap_size,
    )
    .map(|mut runner| {
        // Split the directive's arguments in order: signers back the
        // entry's signer parameters, the rest are placed as typed values.
        let mut signers = Vec::new();
        let mut values = Vec::new();
        for (arg, kind) in args.iter().zip(arg_kinds.iter()) {
            match kind.to_move_value(arg) {
                MoveValue::Signer(addr) => signers.push(addr),
                value => values.push(value),
            }
        }
        let result = runner.run(
            &signers,
            |call, index| call.arg(&values[index]),
            |call| {
                let vals = call
                    .bcs_serialize_return_values()?
                    .iter()
                    .zip(return_kinds)
                    .map(|((_, bytes), kind)| kind.render_bcs(bytes))
                    .collect::<Vec<_>>();
                // SAFETY: the heap (and every pointer the events embed) is
                // live while the interpreter is.
                let events = unsafe { finalize_events_v2(call.interpreter().extensions(), guard) };
                Ok((vals, events))
            },
        );
        gc_count = runner.gc_count();
        match result {
            RunResult::Success((vals, events)) if commit => {
                // Writes that left a resource unchanged are dropped when
                // the session ends, so they are rendered from its effects.
                let writes = runner
                    .finish()
                    .map_err(|err| err.to_string())
                    .and_then(|effects| {
                        resource_changes(guard, &effects).map_err(|err| err.to_string())
                    });
                let (display, change_set) = render_with_writes(&vals, &events, writes);
                changes = change_set;
                RunResult::Success(display)
            },
            RunResult::Success((vals, events)) => {
                RunResult::Success(render_execution_output(&vals, &events, None))
            },
            RunResult::Aborted {
                code,
                message,
                location,
            } => RunResult::Aborted {
                code,
                message,
                location,
            },
            RunResult::Error(err) => RunResult::Error(err),
        }
    });

    let limit = match &outcome {
        Err(err) => err
            .downcast_ref::<VMInternalError>()
            .and_then(resource_limit),
        Ok(RunResult::Error(err)) => resource_limit(err),
        Ok(RunResult::Success(_) | RunResult::Aborted { .. }) => None,
    };
    let output = match outcome {
        // Setup failure (loading, lowering). `{:#}` renders the whole chain;
        // the typed VM error, when there is one, is the source.
        Err(err) => Output {
            display: format!("error: {:#}", err),
            parity: err
                .downcast_ref::<VMInternalError>()
                .map_or(ParityOutcome::Unmappable, describe_v2_error_as_v1),
        },
        Ok(RunResult::Error(err)) => Output {
            display: format!("error: {}", err),
            parity: describe_v2_error_as_v1(&err),
        },
        Ok(RunResult::Aborted {
            code,
            message,
            location,
        }) => {
            let location = match &location {
                AbortLocation::Module(module_id) => render_module_location(module_id),
                AbortLocation::Script => "script".to_string(),
            };
            Output::aborted(render_abort(code, message.as_deref(), &location))
        },
        Ok(RunResult::Success(display)) => Output::success(display),
    };
    V2Output {
        output,
        changes,
        gc_count,
        resource_limit: limit,
    }
}

/// Renders an abort outcome. Both VMs go through this so the abort location
/// participates in the differential comparison.
fn render_abort(code: u64, message: Option<&str>, location: &str) -> String {
    match message {
        Some(message) => format!("aborted: code {} ({}) in {}", code, message, location),
        None => format!("aborted: code {} in {}", code, location),
    }
}

/// The common rendering of a module abort location: `0x<address>::<module>`.
pub(crate) fn render_module_location(module_id: &ModuleId) -> String {
    format!(
        "0x{}::{}",
        module_id.address().short_str_lossless(),
        module_id.name()
    )
}

/// Value kinds supported by differential tests. Strings and vectors are
/// return-only. Both VMs report return values as BCS, so one renderer serves
/// both.
#[derive(Copy, Clone, Debug)]
enum PrimitiveKind {
    Bool,
    U8,
    U16,
    U32,
    U64,
    U128,
    U256,
    I8,
    I16,
    I32,
    I64,
    I128,
    I256,
    Address,
    Signer,
    /// A `String` return value (return-only). Rendered as a UTF-8 string.
    Utf8String,
    /// A `vector<u8>` return value (return-only). Rendered as a `0x…` hex dump
    /// of its bytes.
    ByteVector,
    /// A `vector<u64>` return value (return-only). Rendered as a decimal list
    /// `[a, b, …]`.
    U64Vector,
}

impl PrimitiveKind {
    fn from_type(ty: &Type) -> Option<Self> {
        Some(match ty {
            Type::Bool => PrimitiveKind::Bool,
            Type::U8 => PrimitiveKind::U8,
            Type::U16 => PrimitiveKind::U16,
            Type::U32 => PrimitiveKind::U32,
            Type::U64 => PrimitiveKind::U64,
            Type::U128 => PrimitiveKind::U128,
            Type::U256 => PrimitiveKind::U256,
            Type::I8 => PrimitiveKind::I8,
            Type::I16 => PrimitiveKind::I16,
            Type::I32 => PrimitiveKind::I32,
            Type::I64 => PrimitiveKind::I64,
            Type::I128 => PrimitiveKind::I128,
            Type::I256 => PrimitiveKind::I256,
            Type::Address => PrimitiveKind::Address,
            Type::Signer => PrimitiveKind::Signer,
            _ => return None,
        })
    }

    /// Like [`Self::from_type`] but also recognizes a `0x1::string::String`
    /// return as [`PrimitiveKind::Utf8String`]. Used for return values, which
    /// (unlike arguments) may be a `String`.
    fn from_return_type(ty: &Type, env: &RuntimeEnvironment) -> Self {
        if let Some(kind) = Self::from_type(ty) {
            return kind;
        }
        // `vector<u8>` renders as a hex byte dump (distinct from `String`);
        // `vector<u64>` as a decimal list.
        if let Type::Vector(elem) = ty {
            match elem.ty() {
                Type::U8 => return PrimitiveKind::ByteVector,
                Type::U64 => return PrimitiveKind::U64Vector,
                _ => {},
            }
        }
        if let Ok(TypeTag::Struct(s)) = env.ty_to_ty_tag(ty)
            && s.address == AccountAddress::ONE
            && s.module.as_str() == "string"
            && s.name.as_str() == "String"
        {
            return PrimitiveKind::Utf8String;
        }
        panic!("Only primitive, vector<u8>, vector<u64>, and String return types are supported");
    }

    fn to_move_value(self, s: &str) -> MoveValue {
        match self {
            PrimitiveKind::Bool => MoveValue::Bool(parse_bool_arg(s)),
            PrimitiveKind::U8 => MoveValue::U8(s.parse().expect("invalid u8 literal")),
            PrimitiveKind::U16 => MoveValue::U16(s.parse().expect("invalid u16 literal")),
            PrimitiveKind::U32 => MoveValue::U32(s.parse().expect("invalid u32 literal")),
            PrimitiveKind::U64 => MoveValue::U64(s.parse().expect("invalid u64 literal")),
            PrimitiveKind::U128 => MoveValue::U128(s.parse().expect("invalid u128 literal")),
            PrimitiveKind::U256 => MoveValue::U256(s.parse().expect("invalid u256 literal")),
            PrimitiveKind::I8 => MoveValue::I8(s.parse().expect("invalid i8 literal")),
            PrimitiveKind::I16 => MoveValue::I16(s.parse().expect("invalid i16 literal")),
            PrimitiveKind::I32 => MoveValue::I32(s.parse().expect("invalid i32 literal")),
            PrimitiveKind::I64 => MoveValue::I64(s.parse().expect("invalid i64 literal")),
            PrimitiveKind::I128 => MoveValue::I128(s.parse().expect("invalid i128 literal")),
            PrimitiveKind::I256 => MoveValue::I256(s.parse().expect("invalid i256 literal")),
            PrimitiveKind::Address => {
                let addr = AccountAddress::from_hex_literal(s).expect("invalid address literal");
                MoveValue::Address(addr)
            },
            PrimitiveKind::Signer => {
                let addr = AccountAddress::from_hex_literal(s).expect("invalid signer literal");
                MoveValue::Signer(addr)
            },
            PrimitiveKind::Utf8String | PrimitiveKind::ByteVector | PrimitiveKind::U64Vector => {
                unreachable!("String / vector are return-only kinds")
            },
        }
    }

    /// Renders the BCS bytes of a returned value for cross-VM comparison:
    /// scalars in decimal, addresses in hex, vectors as lists or hex dumps.
    fn render_bcs(self, bytes: &[u8]) -> String {
        match self {
            PrimitiveKind::Bool => (bytes[0] != 0).to_string(),
            PrimitiveKind::U8 => bytes[0].to_string(),
            PrimitiveKind::U16 => u16::from_le_bytes(bytes[..2].try_into().unwrap()).to_string(),
            PrimitiveKind::U32 => u32::from_le_bytes(bytes[..4].try_into().unwrap()).to_string(),
            PrimitiveKind::U64 => u64::from_le_bytes(bytes[..8].try_into().unwrap()).to_string(),
            PrimitiveKind::U128 => u128::from_le_bytes(bytes[..16].try_into().unwrap()).to_string(),
            PrimitiveKind::U256 => U256::from_le_bytes(bytes[..32].try_into().unwrap()).to_string(),
            PrimitiveKind::I8 => (bytes[0] as i8).to_string(),
            PrimitiveKind::I16 => i16::from_le_bytes(bytes[..2].try_into().unwrap()).to_string(),
            PrimitiveKind::I32 => i32::from_le_bytes(bytes[..4].try_into().unwrap()).to_string(),
            PrimitiveKind::I64 => i64::from_le_bytes(bytes[..8].try_into().unwrap()).to_string(),
            PrimitiveKind::I128 => i128::from_le_bytes(bytes[..16].try_into().unwrap()).to_string(),
            PrimitiveKind::I256 => I256::from_le_bytes(bytes[..32].try_into().unwrap()).to_string(),
            // V1 prefixes the signer address with a variant tag; MonoVM emits
            // the bare address, so the final 32 bytes match in both encodings.
            PrimitiveKind::Address | PrimitiveKind::Signer => {
                let arr: [u8; AccountAddress::LENGTH] = bytes
                    [bytes.len() - AccountAddress::LENGTH..]
                    .try_into()
                    .unwrap();
                AccountAddress::new(arr).to_hex_literal()
            },
            PrimitiveKind::Utf8String => {
                render_utf8(&bcs::from_bytes::<Vec<u8>>(bytes).expect("BCS vector<u8>"))
            },
            PrimitiveKind::ByteVector => {
                render_bytes(&bcs::from_bytes::<Vec<u8>>(bytes).expect("BCS vector<u8>"))
            },
            PrimitiveKind::U64Vector => {
                render_u64_list(&bcs::from_bytes::<Vec<u64>>(bytes).expect("BCS vector<u64>"))
            },
        }
    }
}

/// Renders raw UTF-8 bytes as a quoted string for cross-VM comparison.
fn render_utf8(bytes: &[u8]) -> String {
    format!("{:?}", String::from_utf8_lossy(bytes))
}

/// Renders a `vector<u64>` as a decimal list `[a, b, …]` for cross-VM comparison.
fn render_u64_list(vals: &[u64]) -> String {
    let elems: Vec<String> = vals.iter().map(u64::to_string).collect();
    format!("[{}]", elems.join(", "))
}

/// Renders raw bytes as a `0x…` hex string for cross-VM comparison.
fn render_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(2 + bytes.len() * 2);
    s.push_str("0x");
    for b in bytes {
        write!(s, "{b:02x}").unwrap();
    }
    s
}

/// Parse a boolean argument literal. Only `true`/`false` are accepted; the
/// integer kinds parse decimal, so a clear error guards against passing a
/// bool as `0`/`1`.
fn parse_bool_arg(s: &str) -> bool {
    match s {
        "true" => true,
        "false" => false,
        other => panic!("bool args must be `true` or `false`, got {:?}", other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::MatchKind;

    fn kinds(checks: &[Check]) -> Vec<&'static str> {
        checks
            .iter()
            .map(|check| match check {
                Check::V1(..) => "v1",
                Check::V2(..) => "v2",
                Check::GcCount(..) => "gc-count",
                Check::ErrorParity => "error-parity",
            })
            .collect()
    }

    fn only_gc_count_for_v2() -> Vec<Check> {
        vec![
            Check::V1("results: 1".to_string(), MatchKind::Exact),
            Check::GcCount(2),
        ]
    }

    fn v2_and_gc_count() -> Vec<Check> {
        vec![
            Check::V2("results: 1".to_string(), MatchKind::Exact),
            Check::GcCount(2),
        ]
    }

    #[test]
    fn gc_count_is_dropped_where_the_count_changes() {
        let (checks, v2_must_not_fail) =
            applicable_checks(only_gc_count_for_v2(), PerturbConfig::NONE);
        assert_eq!(kinds(&checks), ["v1", "gc-count"]);
        assert!(!v2_must_not_fail);
        if !PerturbConfig::AVAILABLE {
            return;
        }
        let parsed = |spec| PerturbConfig::parse(spec).expect("the spec parses");
        for spec in ["poison", "layout=1"] {
            let (checks, v2_must_not_fail) =
                applicable_checks(only_gc_count_for_v2(), parsed(spec));
            assert_eq!(kinds(&checks), ["v1", "gc-count"], "{spec}");
            assert!(!v2_must_not_fail, "{spec}");
        }
        for spec in ["gc", "skip=dce", "poison,gc"] {
            let (checks, v2_must_not_fail) =
                applicable_checks(only_gc_count_for_v2(), parsed(spec));
            assert_eq!(kinds(&checks), ["v1"], "{spec}");
            assert!(v2_must_not_fail, "{spec}");
            let (checks, v2_must_not_fail) = applicable_checks(v2_and_gc_count(), parsed(spec));
            assert_eq!(kinds(&checks), ["v2"], "{spec}");
            assert!(!v2_must_not_fail, "{spec}");
        }
    }

    #[test]
    fn only_vm_errors_are_v2_failures() {
        let unmappable = Output {
            display: "error: invariant violation".to_string(),
            parity: ParityOutcome::Unmappable,
        };
        assert!(v2_failed(&unmappable));
        assert!(!v2_failed(&Output::aborted("aborted: code 1".to_string())));
        assert!(!v2_failed(&Output::success("results: 1".to_string())));
    }
}
