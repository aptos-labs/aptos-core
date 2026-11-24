// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Executes parsed test steps against both MoveVM and mono-move, producing
//! normalized output for comparison.

use crate::{
    compile::{compile, compile_move_path, compile_move_stdlib, function_def_index, SourceKind},
    engine::{PlacementError, RunResult},
    extensions::{
        seed_extensions, test_user_transaction_context, TEST_CHAIN_ID, TEST_SCRIPT_HASH,
        TEST_SESSION_COUNTER, TEST_STATE_BYTES, TEST_STATE_ITEMS, TEST_TXN_HASH,
    },
    matcher::check_output,
    parser::{Check, PrintSection, Step},
    perturb, print_sections,
    resource_provider::{features_blob, storage_resource_provider},
    transactional_session::{decode_signer, resource_changes},
    InMemoryModuleProvider,
};
use anyhow::{anyhow, bail, ensure};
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
    native::NativeExtensions, run_with_limit_rule, types::InternedType, BytecodeOffset,
    PerturbConfig, ResourceLimit, VMInternalError, VMResult,
};
use mono_move_global_context::{struct_info_at, ExecutionGuard, GlobalContext};
use mono_move_loader::LoaderError;
use mono_move_natives::EventStore;
use mono_move_output::{
    to_contract_events_from_store,
    v1_error::{self, resource_limit, V1Equivalent, V1ErrorInfo},
    v1_return_bcs,
};
use move_binary_format::{
    access::ModuleAccess,
    errors::{Location, VMError},
    file_format::{FunctionDefinitionIndex, SignatureToken, StructHandleIndex},
    CompiledModule,
};
use move_core_types::{
    account_address::AccountAddress,
    effects::{ChangeSet, Op},
    identifier::IdentStr,
    int256::{I256, U256},
    language_storage::{ModuleId, StructTag, TypeTag},
    value::{serialize_values, MoveValue},
    vm_status::{AbortLocation, StatusCode},
};
use move_vm_runtime::{
    data_cache::{MoveVmDataCacheAdapter, TransactionDataCache},
    module_traversal::{TraversalContext, TraversalStorage},
    move_vm::MoveVM,
    native_extensions::NativeContextExtensions,
    native_functions::NativeFunctionTable,
    AsUnsyncModuleStorage, InstantiatedFunctionLoader, LazyLoader, LegacyLoaderConfig,
    RuntimeEnvironment,
};
use move_vm_test_utils::InMemoryStorage;
use move_vm_types::gas::UnmeteredGasMeter;
use std::{collections::BTreeMap, fmt, path::Path, sync::OnceLock};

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
    /// The VM raised no error.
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

    /// Displays a harness diagnostic. Error parity requires an error from the VM.
    fn unrendered(message: String) -> Self {
        Self {
            display: format!("error: {}", message),
            parity: ParityOutcome::NoFailure,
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

/// Renders MonoMove events in emission order for cross-VM comparison.
/// Returns the first error converting an [`EventStore`] entry to a [`ContractEvent`].
///
/// # Safety
///
/// `layouts` must be the execution guard whose layouts describe the events'
/// interned types. Every allocation reachable from the event data must stay
/// live, and no GC may run during serialization.
pub unsafe fn finalize_events_v2(
    extensions: &NativeExtensions,
    layouts: &ExecutionGuard<'_>,
) -> VMResult<Vec<String>> {
    let store = extensions
        .get::<EventStore>()
        .expect("event store installed");
    // SAFETY: forwarded from this function's contract.
    let events = unsafe { to_contract_events_from_store(&store, layouts) }?;
    Ok(render_contract_events(&events))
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

    let runtime_env = RuntimeEnvironment::new(v1_native_table());
    let mut storage = InMemoryStorage::new_with_runtime_environment(runtime_env);
    let mut module_provider = InMemoryModuleProvider::new();
    // Argument parsing and return formatting use the latest published signature.
    let mut published = BTreeMap::new();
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
                for module in &modules {
                    // V1 path.
                    let mut blob = vec![];
                    module
                        .serialize(&mut blob)
                        .map_err(|err| anyhow!("Failed to serialize module: {}", err))?;
                    // Direct insertion lets a test republish a module with a
                    // different function signature without an upgrade check.
                    storage.add_module_bytes(module.self_addr(), module.self_name(), blob.into());

                    // V2 path: stage the bytes; the loader builds executables
                    // lazily on first dispatch.
                    module_provider.add_module(module);
                }
                // Discard cached MonoMove code so later calls see republished modules.
                ctx.maintenance_context().reset_arena_pool();
                // A later print must not lower against types an earlier print
                // loaded from a module this step replaced.
                if modules
                    .iter()
                    .any(|module| published.contains_key(&module.self_id()))
                {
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
                published.extend(modules.into_iter().map(|module| (module.self_id(), module)));
            },
            Step::Execute {
                address,
                module_name,
                function_name,
                type_args,
                args,
                heap_size,
                perturb: perturb_spec,
                commit,
                checks,
            } => {
                let step_perturb = perturb::resolve(perturb_spec.as_deref())?;

                // Run only the VMs the checks require. A V2-only step can call
                // natives such as `aggregator_v2`, whose extension is absent
                // from the V1 harness.
                // `CHECK-GC-COUNT` inspects the V2 collector, so it also needs V2.
                // `CHECK-ERROR-PARITY` compares the two, so it needs both.
                let needs_v1 = checks
                    .iter()
                    .any(|c| matches!(c, Check::V1(..) | Check::ErrorParity));
                let needs_v2 = checks
                    .iter()
                    .any(|c| matches!(c, Check::V2(..) | Check::GcCount(..) | Check::ErrorParity));

                let call = typed_entry_call(
                    &published,
                    &ModuleId::new(address, module_name.clone()),
                    &function_name,
                    &type_args,
                    &args,
                )?;

                let v1 = needs_v1
                    .then(|| {
                        execute_function_v1(
                            &storage,
                            &address,
                            &module_name,
                            &function_name,
                            &type_args,
                            call.as_ref(),
                            commit,
                        )
                    })
                    .transpose()?;

                let v2 = needs_v2
                    .then(|| {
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
                                    &type_args,
                                    call.as_ref(),
                                    heap_size,
                                    commit,
                                )
                            },
                            |v2| v2.as_ref().ok().and_then(|v2| v2.resource_limit),
                        )
                    })
                    .transpose()?;

                let (v2_output, v2_changes, v2_gc_count) = match v2 {
                    Some(v2) => (v2.output, v2.changes, v2.gc_count),
                    None => (Output::success(String::new()), None, None),
                };
                // V1 is the reference: when it ran, its writes are the ones
                // kept, even if it made none (e.g. it aborted).
                let (v1_output, changes) = match v1 {
                    Some(v1) => (v1.output, v1.changes),
                    None => (Output::success(String::new()), v2_changes),
                };
                let (checks, v2_must_not_fail) = applicable_checks(checks, step_perturb);
                check_output(&checks, &v1_output, &v2_output, v2_gc_count)?;
                // Like `CHECK-GC-COUNT`, require that V2 started executing.
                if v2_must_not_fail && (v2_failed(&v2_output) || v2_gc_count.is_none()) {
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
    if !perturb.gc_before_alloc() && !ResourceLimit::Heap.changed_by(perturb) {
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

/// Arguments and return types for one instantiation of a published function.
struct TypedCall {
    args: Vec<MoveValue>,
    /// Checked only after a successful call so tests can observe aborts and VM errors
    /// from functions with unsupported return types.
    return_kinds: Result<Vec<ReturnKind>, String>,
}

/// Parses arguments using the function's instantiated signature. A published
/// module shadows the entire prelude module of the same ID. A missing module
/// or function fails the test before either VM loads it.
///
/// A type argument count mismatch returns `Ok(None)` without inspecting
/// `args`, so each selected VM can report its own load error. The harness
/// skips execution on that path.
///
/// With the expected type argument count, an unsupported parameter type,
/// wrong value count, or invalid literal fails the test before loading.
fn typed_entry_call(
    published: &BTreeMap<ModuleId, CompiledModule>,
    module_id: &ModuleId,
    function_name: &IdentStr,
    type_args: &[TypeTag],
    args: &[String],
) -> anyhow::Result<Option<TypedCall>> {
    let function = format!("{}::{}", render_module_location(module_id), function_name);
    let module = published
        .get(module_id)
        .or_else(|| {
            prelude_modules().find(|module| {
                module.self_addr() == module_id.address() && module.self_name() == module_id.name()
            })
        })
        .ok_or_else(|| anyhow!("`{}` names an unpublished module", function))?;
    let def_index = function_def_index(module, function_name.as_str())
        .ok_or_else(|| anyhow!("`{}` names a function its module does not define", function))?;
    let handle = module.function_handle_at(module.function_def_at(def_index).function);
    if type_args.len() != handle.type_parameters.len() {
        return Ok(None);
    }
    let param_kinds = signature_kinds(
        &module.signature_at(handle.parameters).0,
        |token| parameter_type_tag(module, token, type_args),
        PrimitiveKind::from_type_tag,
    )
    .map_err(|type_name| {
        anyhow!(
            "`{}` takes an argument of unsupported type {}",
            function,
            type_name
        )
    })?;
    ensure!(
        param_kinds.len() == args.len(),
        "`{}` takes {} arguments, but the step passes {}",
        function,
        param_kinds.len(),
        args.len()
    );
    let arg_values = param_kinds
        .iter()
        .zip(args)
        .enumerate()
        .map(|(index, (kind, literal))| {
            kind.to_move_value(literal).map_err(|err| {
                anyhow!(
                    "`{}` argument {} of {}, `{}`, does not parse as {:?}: {:#}",
                    function,
                    index.saturating_add(1),
                    args.len(),
                    literal,
                    kind,
                    err
                )
            })
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let return_kinds = signature_kinds(
        &module.signature_at(handle.return_).0,
        |token| instantiated_type_tag(module, token, type_args),
        ReturnKind::from_type_tag,
    )
    .map_err(|type_name| {
        format!(
            "`{}` returns a value of unsupported type {}",
            function, type_name
        )
    });
    Ok(Some(TypedCall {
        args: arg_values,
        return_kinds,
    }))
}

/// Classifies parameter or return types in declaration order, reporting the first unsupported type.
fn signature_kinds<Kind>(
    tokens: &[SignatureToken],
    type_tag_of: impl Fn(&SignatureToken) -> Option<TypeTag>,
    kind_of: impl Fn(&TypeTag) -> Option<Kind>,
) -> Result<Vec<Kind>, String> {
    tokens
        .iter()
        .map(|token| {
            let tag = type_tag_of(token);
            tag.as_ref().and_then(&kind_of).ok_or_else(|| match tag {
                Some(tag) => tag.to_canonical_string(),
                None => format!("{:?}", token),
            })
        })
        .collect()
}

/// Resolves a parameter's type for argument parsing. After type substitution,
/// both `&signer` and `signer` take a signer value.
fn parameter_type_tag(
    module: &CompiledModule,
    token: &SignatureToken,
    type_args: &[TypeTag],
) -> Option<TypeTag> {
    if let SignatureToken::Reference(inner) = token {
        return instantiated_type_tag(module, inner, type_args)
            .filter(|tag| *tag == TypeTag::Signer);
    }
    instantiated_type_tag(module, token, type_args)
}

/// Substitutes `type_args` into `token` to form a type tag. Returns [`None`] if
/// the token contains a reference, a function type, or an unbound type parameter.
fn instantiated_type_tag(
    module: &CompiledModule,
    token: &SignatureToken,
    type_args: &[TypeTag],
) -> Option<TypeTag> {
    let struct_tag = |handle: StructHandleIndex, struct_type_args: Vec<TypeTag>| {
        let (address, module_name, struct_name) = struct_info_at(module, handle);
        TypeTag::Struct(Box::new(StructTag {
            address: *address,
            module: module_name.to_owned(),
            name: struct_name.to_owned(),
            type_args: struct_type_args,
        }))
    };
    Some(match token {
        SignatureToken::Bool => TypeTag::Bool,
        SignatureToken::U8 => TypeTag::U8,
        SignatureToken::U16 => TypeTag::U16,
        SignatureToken::U32 => TypeTag::U32,
        SignatureToken::U64 => TypeTag::U64,
        SignatureToken::U128 => TypeTag::U128,
        SignatureToken::U256 => TypeTag::U256,
        SignatureToken::I8 => TypeTag::I8,
        SignatureToken::I16 => TypeTag::I16,
        SignatureToken::I32 => TypeTag::I32,
        SignatureToken::I64 => TypeTag::I64,
        SignatureToken::I128 => TypeTag::I128,
        SignatureToken::I256 => TypeTag::I256,
        SignatureToken::Address => TypeTag::Address,
        SignatureToken::Signer => TypeTag::Signer,
        SignatureToken::Vector(element) => {
            TypeTag::Vector(Box::new(instantiated_type_tag(module, element, type_args)?))
        },
        SignatureToken::Struct(handle) => struct_tag(*handle, vec![]),
        SignatureToken::StructInstantiation(handle, tokens) => struct_tag(
            *handle,
            tokens
                .iter()
                .map(|token| instantiated_type_tag(module, token, type_args))
                .collect::<Option<Vec<_>>>()?,
        ),
        SignatureToken::TypeParameter(index) => type_args.get(usize::from(*index))?.clone(),
        SignatureToken::Reference(_)
        | SignatureToken::MutableReference(_)
        | SignatureToken::Function(..) => return None,
    })
}

fn loaded_despite_type_arg_count() -> Output {
    Output::unrendered(
        "the function loaded although the step's type argument count differs from its type \
         parameter count"
            .to_string(),
    )
}

/// Renders BCS return values in signature order. A decode error occupies only
/// that value's slot and includes its hex bytes, expected kind, and error.
/// Only a return count mismatch yields `Err`.
fn render_return_values(kinds: &[ReturnKind], values: &[Vec<u8>]) -> Result<Vec<String>, String> {
    if kinds.len() != values.len() {
        return Err(format!(
            "the function returned {} values, but its signature declares {}",
            values.len(),
            kinds.len()
        ));
    }
    Ok(kinds
        .iter()
        .zip(values)
        .map(|(kind, bytes)| {
            kind.render_bcs(bytes).unwrap_or_else(|err| {
                format!(
                    "<{} does not decode as {}: {:#}>",
                    render_bytes(bytes),
                    kind,
                    err
                )
            })
        })
        .collect())
}

/// Preserves return order and converts top-level signers to the V1 encoding
/// that the shared return decoder expects. Other values keep their original bytes.
fn v1_encoded_returns(values: Vec<(InternedType, Vec<u8>)>) -> Result<Vec<Vec<u8>>, String> {
    let count = values.len();
    values
        .into_iter()
        .enumerate()
        .map(|(index, (ty, bytes))| {
            let len = bytes.len();
            v1_return_bcs(ty, bytes).map_err(|err| {
                format!(
                    "return value {} of {} ({} bytes) does not convert to V1's encoding: {}",
                    index.saturating_add(1),
                    count,
                    len,
                    err
                )
            })
        })
        .collect()
}

struct V1Output {
    output: Output,
    /// Resource writes collected after a successful V1 call with `--commit`.
    changes: Option<ChangeSet>,
}

impl V1Output {
    fn without_changes(output: Output) -> Self {
        Self {
            output,
            changes: None,
        }
    }
}

/// Runs the function on V1. An unsupported return type fails the test only
/// after a successful call.
fn execute_function_v1(
    storage: &InMemoryStorage,
    address: &AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    type_args: &[TypeTag],
    call: Option<&TypedCall>,
    commit: bool,
) -> anyhow::Result<V1Output> {
    let mut gas_meter = UnmeteredGasMeter;

    let traversal_storage = TraversalStorage::new();
    let mut traversal_context = TraversalContext::new(&traversal_storage);

    let module_storage = storage.as_unsync_module_storage();
    let loader = LazyLoader::new(&module_storage);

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
    // Report load errors as VM output so the step's checks can match them.
    let function = match loader.load_instantiated_function(
        &LegacyLoaderConfig::unmetered(),
        &mut gas_meter,
        &mut traversal_context,
        &ModuleId::new(*address, module_name.to_owned()),
        function_name,
        type_args,
    ) {
        Ok(function) => function,
        Err(err) => return Ok(V1Output::without_changes(v1_failure_output(&err))),
    };
    let Some(call) = call else {
        return Ok(V1Output::without_changes(loaded_despite_type_arg_count()));
    };
    let result = match MoveVM::execute_loaded_function(
        function,
        serialize_values(&call.args),
        &mut MoveVmDataCacheAdapter::new(&mut data_cache, storage, &loader),
        &mut gas_meter,
        &mut traversal_context,
        &mut extensions,
        &loader,
    ) {
        Ok(result) => result,
        Err(err) => return Ok(V1Output::without_changes(v1_failure_output(&err))),
    };
    let return_kinds = match &call.return_kinds {
        Ok(return_kinds) => return_kinds,
        Err(message) => bail!("{}, so the harness cannot render what V1 returned", message),
    };
    let return_values = result
        .return_values
        .into_iter()
        .map(|(bytes, _layout)| bytes)
        .collect::<Vec<_>>();
    let vals = match render_return_values(return_kinds, &return_values) {
        Ok(vals) => vals,
        Err(message) => return Ok(V1Output::without_changes(Output::unrendered(message))),
    };
    let events = finalize_events_v1(&extensions);
    let (display, changes) = if commit {
        let writes = data_cache
            .into_effects(&module_storage)
            .map_err(|err| err.to_string());
        render_with_writes(&vals, &events, writes)
    } else {
        (render_execution_output(&vals, &events, None), None)
    };
    Ok(V1Output {
        output: Output::success(display),
        changes,
    })
}

/// Formats Move aborts for text checks and supplies the expected V1 error
/// for `CHECK-ERROR-PARITY` on other failures.
fn v1_failure_output(err: &VMError) -> Output {
    if err.major_status() == StatusCode::ABORTED
        && let Some(code) = err.sub_status()
    {
        return Output::aborted(render_abort(
            code,
            err.message().map(String::as_str),
            &render_error_location(err.location()),
        ));
    }
    Output {
        display: format!("error: {}", err),
        parity: ParityOutcome::Comparable(V1Failure {
            failure: render_v1_failure(
                err.major_status(),
                err.sub_status(),
                err.message().map(String::as_str),
            ),
            location: Some(render_v1_location(
                err.location(),
                // Interpreter errors identify the faulting instruction when available.
                err.offsets().last().copied(),
            )),
        }),
    }
}

/// Output of a MonoMove execution.
struct V2Output {
    output: Output,
    /// The writes to commit: present when the step commits and succeeded.
    changes: Option<ChangeSet>,
    /// Absent if MonoMove failed to load or prepare the call.
    gc_count: Option<usize>,
    /// The resource limit the run failed at, if any.
    resource_limit: Option<ResourceLimit>,
}

/// Runs the function on MonoMove. An unsupported return type fails the test
/// only after the VM produces the return values and events.
fn execute_function_v2(
    guard: &ExecutionGuard<'_>,
    module_provider: &InMemoryModuleProvider,
    storage: &InMemoryStorage,
    address: &AccountAddress,
    module_name: &IdentStr,
    function_name: &IdentStr,
    type_args: &[TypeTag],
    call: Option<&TypedCall>,
    heap_size: Option<usize>,
    commit: bool,
) -> anyhow::Result<V2Output> {
    // For differential tests, treat transaction as a user transaction.
    let extensions = seed_extensions(true);
    let resource_provider = storage_resource_provider(guard, storage);

    // Run through the shared pipeline engine. Argument placement and result
    // reading mirror mono-move's frame slot layout.
    let mut runner = match crate::engine::mono_runner(
        guard,
        module_provider,
        &resource_provider,
        *address,
        module_name,
        function_name,
        type_args,
        extensions,
        heap_size,
    ) {
        Ok(runner) => runner,
        // Setup failure (loading, lowering). `{:#}` renders the whole chain;
        // the typed VM error, when there is one, is the source.
        Err(err) => {
            let vm_error = err.downcast_ref::<VMInternalError>();
            return Ok(V2Output {
                output: Output {
                    display: format!("error: {:#}", err),
                    parity: vm_error.map_or(ParityOutcome::Unmappable, describe_v2_error_as_v1),
                },
                changes: None,
                gc_count: None,
                resource_limit: vm_error.and_then(resource_limit),
            });
        },
    };
    let Some(call) = call else {
        return Ok(V2Output {
            output: loaded_despite_type_arg_count(),
            changes: None,
            gc_count: None,
            resource_limit: None,
        });
    };

    // The runner takes signers separately and consumes each group in parameter order.
    let mut signers = Vec::new();
    let mut values = Vec::new();
    for arg in &call.args {
        if let MoveValue::Signer(addr) = arg {
            signers.push(*addr);
        } else {
            values.push(arg);
        }
    }
    let result = runner.run(
        &signers,
        values.len(),
        |builder, index| {
            let value = values
                .get(index)
                .ok_or_else(|| VMInternalError::new(PlacementError::MissingArgument))?;
            builder.arg(*value)
        },
        |completed| {
            // The result owns the bytes, and `guard` keeps the interned types
            // alive for conversion after this callback returns.
            let return_values = completed.bcs_serialize_return_values()?;
            // SAFETY: the completed call keeps the event data and all reachable
            // allocations live. `guard` supplies each event type's layout, and
            // no GC runs during serialization.
            let events =
                unsafe { finalize_events_v2(completed.interpreter().extensions(), guard) }?;
            Ok((return_values, events))
        },
    );
    let gc_count = runner.gc_count();
    let limit = match &result {
        RunResult::Error(err) => resource_limit(err),
        RunResult::Success(_) | RunResult::Aborted { .. } => None,
    };

    let (output, changes) = match result {
        RunResult::Success((return_values, events)) => {
            let return_kinds = match &call.return_kinds {
                Ok(return_kinds) => return_kinds,
                Err(message) => {
                    bail!("{}, so the harness cannot render what V2 returned", message)
                },
            };
            match v1_encoded_returns(return_values)
                .and_then(|encoded| render_return_values(return_kinds, &encoded))
            {
                Err(message) => (Output::unrendered(message), None),
                Ok(vals) if commit => {
                    // Finishing the session filters out writes that left a resource unchanged.
                    let writes =
                        runner
                            .finish()
                            .map_err(|err| err.to_string())
                            .and_then(|effects| {
                                resource_changes(guard, &effects).map_err(|err| err.to_string())
                            });
                    let (display, changes) = render_with_writes(&vals, &events, writes);
                    (Output::success(display), changes)
                },
                Ok(vals) => (
                    Output::success(render_execution_output(&vals, &events, None)),
                    None,
                ),
            }
        },
        RunResult::Aborted {
            code,
            message,
            location,
        } => {
            let location = match &location {
                AbortLocation::Module(module_id) => render_module_location(module_id),
                AbortLocation::Script => "script".to_string(),
            };
            (
                Output::aborted(render_abort(code, message.as_deref(), &location)),
                None,
            )
        },
        RunResult::Error(err) => (
            Output {
                display: format!("error: {}", err),
                parity: describe_v2_error_as_v1(&err),
            },
            None,
        ),
    };
    Ok(V2Output {
        output,
        changes,
        gc_count,
        resource_limit: limit,
    })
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

/// Scalar types supported in both arguments and return values.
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
}

impl PrimitiveKind {
    /// Returns [`None`] for a type that is not a scalar.
    fn from_type_tag(tag: &TypeTag) -> Option<Self> {
        Some(match tag {
            TypeTag::Bool => PrimitiveKind::Bool,
            TypeTag::U8 => PrimitiveKind::U8,
            TypeTag::U16 => PrimitiveKind::U16,
            TypeTag::U32 => PrimitiveKind::U32,
            TypeTag::U64 => PrimitiveKind::U64,
            TypeTag::U128 => PrimitiveKind::U128,
            TypeTag::U256 => PrimitiveKind::U256,
            TypeTag::I8 => PrimitiveKind::I8,
            TypeTag::I16 => PrimitiveKind::I16,
            TypeTag::I32 => PrimitiveKind::I32,
            TypeTag::I64 => PrimitiveKind::I64,
            TypeTag::I128 => PrimitiveKind::I128,
            TypeTag::I256 => PrimitiveKind::I256,
            TypeTag::Address => PrimitiveKind::Address,
            TypeTag::Signer => PrimitiveKind::Signer,
            TypeTag::Vector(_) | TypeTag::Struct(_) | TypeTag::Function(_) => return None,
        })
    }

    fn to_move_value(self, literal: &str) -> anyhow::Result<MoveValue> {
        Ok(match self {
            PrimitiveKind::Bool => MoveValue::Bool(literal.parse()?),
            PrimitiveKind::U8 => MoveValue::U8(literal.parse()?),
            PrimitiveKind::U16 => MoveValue::U16(literal.parse()?),
            PrimitiveKind::U32 => MoveValue::U32(literal.parse()?),
            PrimitiveKind::U64 => MoveValue::U64(literal.parse()?),
            PrimitiveKind::U128 => MoveValue::U128(literal.parse()?),
            PrimitiveKind::U256 => MoveValue::U256(literal.parse()?),
            PrimitiveKind::I8 => MoveValue::I8(literal.parse()?),
            PrimitiveKind::I16 => MoveValue::I16(literal.parse()?),
            PrimitiveKind::I32 => MoveValue::I32(literal.parse()?),
            PrimitiveKind::I64 => MoveValue::I64(literal.parse()?),
            PrimitiveKind::I128 => MoveValue::I128(literal.parse()?),
            PrimitiveKind::I256 => MoveValue::I256(literal.parse()?),
            PrimitiveKind::Address => {
                MoveValue::Address(AccountAddress::from_hex_literal(literal)?)
            },
            PrimitiveKind::Signer => MoveValue::Signer(AccountAddress::from_hex_literal(literal)?),
        })
    }

    /// Decodes exactly one BCS value. Integers display in decimal, addresses
    /// and signers in hex. Signer bytes must use V1's master signer encoding.
    fn render_bcs(self, bytes: &[u8]) -> anyhow::Result<String> {
        Ok(match self {
            PrimitiveKind::Bool => bcs::from_bytes::<bool>(bytes)?.to_string(),
            PrimitiveKind::U8 => bcs::from_bytes::<u8>(bytes)?.to_string(),
            PrimitiveKind::U16 => bcs::from_bytes::<u16>(bytes)?.to_string(),
            PrimitiveKind::U32 => bcs::from_bytes::<u32>(bytes)?.to_string(),
            PrimitiveKind::U64 => bcs::from_bytes::<u64>(bytes)?.to_string(),
            PrimitiveKind::U128 => bcs::from_bytes::<u128>(bytes)?.to_string(),
            PrimitiveKind::U256 => bcs::from_bytes::<U256>(bytes)?.to_string(),
            PrimitiveKind::I8 => bcs::from_bytes::<i8>(bytes)?.to_string(),
            PrimitiveKind::I16 => bcs::from_bytes::<i16>(bytes)?.to_string(),
            PrimitiveKind::I32 => bcs::from_bytes::<i32>(bytes)?.to_string(),
            PrimitiveKind::I64 => bcs::from_bytes::<i64>(bytes)?.to_string(),
            PrimitiveKind::I128 => bcs::from_bytes::<i128>(bytes)?.to_string(),
            PrimitiveKind::I256 => bcs::from_bytes::<I256>(bytes)?.to_string(),
            PrimitiveKind::Address => bcs::from_bytes::<AccountAddress>(bytes)?.to_hex_literal(),
            PrimitiveKind::Signer => decode_signer(bytes)
                .ok_or_else(|| anyhow!("not a signer in V1's encoding"))?
                .to_hex_literal(),
        })
    }
}

/// The declared return type determines how both VMs' BCS output is displayed.
#[derive(Copy, Clone, Debug)]
enum ReturnKind {
    Primitive(PrimitiveKind),
    /// `0x1::string::String` displays as quoted UTF-8.
    Utf8String,
    /// `vector<u8>` displays as `0x` followed by hex bytes.
    ByteVector,
    /// `vector<u64>` displays as a list of decimal integers.
    U64Vector,
}

impl ReturnKind {
    /// Returns [`None`] for types the harness does not render.
    fn from_type_tag(tag: &TypeTag) -> Option<Self> {
        match tag {
            TypeTag::Vector(element) if **element == TypeTag::U8 => Some(ReturnKind::ByteVector),
            TypeTag::Vector(element) if **element == TypeTag::U64 => Some(ReturnKind::U64Vector),
            TypeTag::Struct(struct_tag) if struct_tag.is_std_string(&AccountAddress::ONE) => {
                Some(ReturnKind::Utf8String)
            },
            TypeTag::Bool
            | TypeTag::U8
            | TypeTag::U16
            | TypeTag::U32
            | TypeTag::U64
            | TypeTag::U128
            | TypeTag::U256
            | TypeTag::I8
            | TypeTag::I16
            | TypeTag::I32
            | TypeTag::I64
            | TypeTag::I128
            | TypeTag::I256
            | TypeTag::Address
            | TypeTag::Signer
            | TypeTag::Vector(_)
            | TypeTag::Struct(_)
            | TypeTag::Function(_) => PrimitiveKind::from_type_tag(tag).map(ReturnKind::Primitive),
        }
    }

    /// Renders exactly one BCS value of the declared type for comparison.
    fn render_bcs(self, bytes: &[u8]) -> anyhow::Result<String> {
        Ok(match self {
            ReturnKind::Primitive(kind) => kind.render_bcs(bytes)?,
            ReturnKind::Utf8String => format!("{:?}", bcs::from_bytes::<String>(bytes)?),
            ReturnKind::ByteVector => render_bytes(&bcs::from_bytes::<Vec<u8>>(bytes)?),
            ReturnKind::U64Vector => render_u64_list(&bcs::from_bytes::<Vec<u64>>(bytes)?),
        })
    }
}

impl fmt::Display for ReturnKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReturnKind::Primitive(kind) => write!(formatter, "{:?}", kind),
            ReturnKind::Utf8String | ReturnKind::ByteVector | ReturnKind::U64Vector => {
                write!(formatter, "{:?}", self)
            },
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{parse, MatchKind};

    /// Publishes `functions` in `0x42::args` and returns the error from running `steps`.
    fn test_error(functions: &str, steps: &str) -> String {
        let source = format!(
            "// RUN: publish\nmodule 0x42::args {{\n{}\n}}\n{}\n",
            functions, steps
        );
        let steps = parse(&source).expect("test source parses");
        let err = run_test(steps, SourceKind::Move, Path::new("inline.move"))
            .expect_err("the test fails");
        format!("{:#}", err)
    }

    fn assert_starts_with(message: &str, expected_prefix: &str) {
        assert!(message.starts_with(expected_prefix), "{}", message);
    }

    fn assert_harness_error(execute_line: &str, expected_prefix: &str) {
        let functions = "
            public fun add(lhs: u8, rhs: u8): u8 { lhs + rhs }
            public fun negate(flag: bool): bool { !flag }
            public fun pay(_account: signer, amount: u64): u64 { amount }
        ";
        let steps = format!("{}\n// CHECK: results: 0", execute_line);
        assert_starts_with(&test_error(functions, &steps), expected_prefix);
    }

    #[test]
    fn out_of_range_integer_literal_fails_the_test() {
        assert_harness_error(
            "// RUN: execute 0x42::args::add --args 7, 300",
            "`0x42::args::add` argument 2 of 2, `300`, does not parse as U8: ",
        );
    }

    #[test]
    fn integer_literal_for_bool_fails_the_test() {
        assert_harness_error(
            "// RUN: execute 0x42::args::negate --args 1",
            "`0x42::args::negate` argument 1 of 1, `1`, does not parse as Bool: ",
        );
    }

    #[test]
    fn malformed_signer_literal_fails_the_test() {
        assert_harness_error(
            "// RUN: execute 0x42::args::pay --args alice, 5",
            "`0x42::args::pay` argument 1 of 2, `alice`, does not parse as Signer: ",
        );
    }

    #[test]
    fn byte_vector_parameter_fails_the_test() {
        let functions = "public fun size(bytes: vector<u8>): u64 { std::vector::length(&bytes) }";
        // The unsupported parameter type takes precedence over the argument count.
        for args in ["1", "1, 2"] {
            let steps = format!(
                "// RUN: execute 0x42::args::size --args {}\n// CHECK: results: 1",
                args
            );
            assert_starts_with(
                &test_error(functions, &steps),
                "`0x42::args::size` takes an argument of unsupported type vector<u8>",
            );
        }
    }

    #[test]
    fn string_parameter_fails_the_test() {
        assert_starts_with(
            &test_error(
                "public fun len(text: std::string::String): u64 { std::string::length(&text) }",
                "// RUN: execute 0x42::args::len --args abc\n// CHECK: results: 3",
            ),
            "`0x42::args::len` takes an argument of unsupported type 0x1::string::String",
        );
    }

    #[test]
    fn byte_vector_type_argument_for_parameter_fails_the_test() {
        assert_starts_with(
            &test_error(
                "public fun id<T>(value: T): T { value }",
                "// RUN: execute 0x42::args::id --type-args vector<u8> --args 1\n\
                 // CHECK: results: 1",
            ),
            "`0x42::args::id` takes an argument of unsupported type vector<u8>",
        );
    }

    #[test]
    fn mutable_signer_reference_parameter_fails_the_test() {
        assert_starts_with(
            &test_error(
                "public fun probe(_account: &mut signer): u64 { 1 }",
                "// RUN: execute 0x42::args::probe --args 0x7\n// CHECK: results: 1",
            ),
            "`0x42::args::probe` takes an argument of unsupported type MutableReference(Signer)",
        );
    }

    #[test]
    fn returned_signer_reference_fails_the_test() {
        assert_starts_with(
            &test_error(
                "public fun same(account: &signer): &signer { account }",
                "// RUN: execute 0x42::args::same --args 0x7\n// CHECK: results: 0x7",
            ),
            "`0x42::args::same` returns a value of unsupported type Reference(Signer)",
        );
    }

    #[test]
    fn wrong_argument_count_fails_the_test() {
        assert_harness_error(
            "// RUN: execute 0x42::args::add --args 1",
            "`0x42::args::add` takes 2 arguments, but the step passes 1",
        );
    }

    #[test]
    fn unpublished_module_fails_the_test() {
        assert_harness_error(
            "// RUN: execute 0x42::missing::add --args 1, 2",
            "`0x42::missing::add` names an unpublished module",
        );
    }

    #[test]
    fn undefined_function_fails_the_test() {
        assert_harness_error(
            "// RUN: execute 0x42::args::subtract --args 2, 1",
            "`0x42::args::subtract` names a function its module does not define",
        );
    }

    const BOXED: &str = "struct Box has drop { value: u64 }\n\
                         public fun boxed(): Box { Box { value: 1 } }";

    #[test]
    fn returned_struct_fails_the_test() {
        assert_starts_with(
            &test_error(
                BOXED,
                "// RUN: execute 0x42::args::boxed\n// CHECK: results: 1",
            ),
            "`0x42::args::boxed` returns a value of unsupported type 0x42::args::Box, so the \
             harness cannot render what V1 returned",
        );
    }

    #[test]
    fn returned_struct_on_v2_only_step_fails_the_test() {
        assert_starts_with(
            &test_error(
                BOXED,
                "// RUN: execute 0x42::args::boxed\n// CHECK-V2: results: 1",
            ),
            "`0x42::args::boxed` returns a value of unsupported type 0x42::args::Box, so the \
             harness cannot render what V2 returned",
        );
    }

    #[test]
    fn gc_count_of_call_rejected_at_load_fails_the_test() {
        let message = test_error(
            "public fun pick<T>(value: u64): u64 { value }",
            "// RUN: execute 0x42::args::pick --args 7\n// CHECK-GC-COUNT: 0",
        );
        assert_starts_with(&message, "CHECK-GC-COUNT:");
        assert!(
            message.contains("takes 1 type arguments, got 0"),
            "{}",
            message
        );
    }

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
