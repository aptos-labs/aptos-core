// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! MonoVM adapter for the shared transactional test framework.
//!
//! Task parsing, compilation, and publishing checks use V1's infrastructure.
//! Publish tasks also apply MonoVM loading checks before updating storage.
//! Function and script run tasks execute on MonoVM and render
//! outcomes in V1's baseline format.

use crate::{
    perturb,
    transactional_session::{
        ArgumentError, PublishError, RunError, RunOutcome, RunReport, TransactionalSession,
    },
};
use anyhow::{bail, Result};
use legacy_move_compiler::shared::known_attributes::KnownAttribute;
use mono_move_core::PerturbConfig;
use mono_move_output::v1_error::{v1_vm_error, MonoFailure};
use move_binary_format::{
    errors::{set_stable_test_display, Location, PartialVMError, VMError},
    file_format::CompiledScript,
    CompiledModule,
};
use move_command_line_common::address::ParsedAddress;
use move_core_types::{
    account_address::AccountAddress,
    identifier::{IdentStr, Identifier},
    language_storage::{ModuleId, TypeTag},
    value::{serialize_values, MoveTypeLayout, MoveValue},
    vm_status::StatusCode,
};
use move_transactional_test_runner::{
    framework::{run_test_impl_with_baseline, BaselineTarget, CompiledState, MoveTestAdapter},
    tasks::{taskify, EmptyCommand, InitCommand, SyntaxChoice, TaskCommand, TaskInput},
    vm_test_harness::{
        append_line, compiled_state_with_stdlib, deserialize_value, function_execution_error,
        precompiled_v2_stdlib, publish_error, render_writes, script_execution_error,
        serialize_module, serialize_script, stage_precompiled_stdlib, type_layout, view_resource,
        AdapterExecuteArgs, AdapterPublishArgs, PrecompiledFilesModules, TestRunConfig,
    },
};
use move_vm_runtime::move_vm::SerializedReturnValues;
use move_vm_types::values::Value;
use std::{collections::BTreeSet, path::Path};

/// Task syntax and arguments parsed for [`MonoVMTestAdapter`].
type MonoVMTaskCommand =
    TaskCommand<EmptyCommand, AdapterPublishArgs, (), AdapterExecuteArgs, EmptyCommand>;

/// Returns whether the source contains only supported tasks: initialization,
/// bytecode printing, module publishing, resource viewing, and unmetered runs
/// of a module function or script.
pub fn supports_source(path: &Path) -> Result<bool> {
    // Only `run` tasks with `--gas-budget` are unsupported. Skip task parsing
    // when the flag is absent to reduce trial registration cost in each nextest
    // test process.
    if !std::fs::read_to_string(path)?.contains("--gas-budget") {
        return Ok(true);
    }
    Ok(taskify::<MonoVMTaskCommand>(path)?
        .iter()
        .all(|task| match &task.command {
            TaskCommand::Init(..)
            | TaskCommand::PrintBytecode(..)
            | TaskCommand::Publish(..)
            | TaskCommand::View(..) => true,
            TaskCommand::Run(command, _) => command.gas_budget.is_none(),
            TaskCommand::Subcommand(..) => false,
        }))
}

pub struct MonoVMTestAdapter<'a> {
    compiled_state: CompiledState<'a>,
    session: TransactionalSession,
    default_syntax: SyntaxChoice,
    run_config: TestRunConfig,
}

impl<'a> MoveTestAdapter<'a> for MonoVMTestAdapter<'a> {
    type ExtraInitArgs = EmptyCommand;
    type ExtraPublishArgs = AdapterPublishArgs;
    type ExtraRunArgs = AdapterExecuteArgs;
    type ExtraValueArgs = ();
    type Subcommand = EmptyCommand;

    fn compiled_state(&mut self) -> &mut CompiledState<'a> {
        &mut self.compiled_state
    }

    fn default_syntax(&self) -> SyntaxChoice {
        self.default_syntax
    }

    fn known_attributes(&self) -> &BTreeSet<String> {
        KnownAttribute::get_all_attribute_names()
    }

    fn run_config(&self) -> TestRunConfig {
        self.run_config.clone()
    }

    fn init(
        default_syntax: SyntaxChoice,
        run_config: TestRunConfig,
        pre_compiled_deps_v2: &'a PrecompiledFilesModules,
        task_opt: Option<TaskInput<(InitCommand, EmptyCommand)>>,
    ) -> (Self, Option<String>) {
        set_stable_test_display();
        let mut session = TransactionalSession::new(&run_config.vm_config, run_perturb(None));
        session.commit(stage_precompiled_stdlib(
            session.storage(),
            pre_compiled_deps_v2,
        ));
        let adapter = Self {
            compiled_state: compiled_state_with_stdlib(
                pre_compiled_deps_v2,
                task_opt.map(|task| task.command.0),
            ),
            session,
            default_syntax,
            run_config,
        };
        (adapter, None)
    }

    fn publish_module(
        &mut self,
        module: CompiledModule,
        _named_addr_opt: Option<Identifier>,
        _gas_budget: Option<u64>,
        extra_args: Self::ExtraPublishArgs,
    ) -> Result<(Option<String>, CompiledModule)> {
        let module_bytes = serialize_module(self.session.storage(), &module)?;
        let id = module.self_id();
        self.session
            .publish(
                id.address(),
                self.run_config.publish_compatibility(&extra_args),
                vec![module_bytes],
            )
            .map_err(|err| match err {
                PublishError::Staging(vm_error) => {
                    publish_error(&id, &vm_error, extra_args.verbose)
                },
                mono_load @ PublishError::MonoLoad { .. } => anyhow::Error::new(mono_load),
            })?;
        Ok((None, module))
    }

    /// Runs the script unmetered and returns diagnostic text only on failure.
    fn execute_script(
        &mut self,
        script: CompiledScript,
        type_args: Vec<TypeTag>,
        signers: Vec<ParsedAddress>,
        args: Vec<MoveValue>,
        gas_budget: Option<u64>,
        extra_args: Self::ExtraRunArgs,
    ) -> Option<String> {
        if let Some(error) = gas_budget_error(gas_budget) {
            return Some(error);
        }
        let script_bytes = match serialize_script(self.session.storage(), &script) {
            Ok(script_bytes) => script_bytes,
            Err(err) => return Some(format!("Error: {err}")),
        };
        let signers = self.compiled_state.resolve_signers(signers);
        let args = serialize_values(&args);
        let result = self.session.run_script(
            &script_bytes,
            &type_args,
            &signers,
            &args,
            extra_args.heap_size,
            run_perturb(extra_args.perturb.as_deref()),
        );
        let effects = self.effects_report(&result);
        let output = self
            .run_result(
                result.map(|report| report.outcome),
                script_execution_error,
                extra_args.verbose,
            )
            .err()
            .map(|error| format!("Error: {error}"));
        append_line(output, effects)
    }

    /// Runs the function unmetered.
    fn call_function(
        &mut self,
        module: &ModuleId,
        function: &IdentStr,
        type_args: Vec<TypeTag>,
        signers: Vec<ParsedAddress>,
        args: Vec<MoveValue>,
        gas_budget: Option<u64>,
        extra_args: Self::ExtraRunArgs,
    ) -> Option<String> {
        if let Some(error) = gas_budget_error(gas_budget) {
            return Some(error);
        }
        let signers = self.compiled_state.resolve_signers(signers);
        let args = serialize_values(&args);
        let result = self.session.run(
            module,
            function,
            &type_args,
            &signers,
            &args,
            extra_args.heap_size,
            run_perturb(extra_args.perturb.as_deref()),
        );
        let effects = self.effects_report(&result);
        let output = match self.run_result(
            result.map(|report| report.outcome),
            function_execution_error,
            extra_args.verbose,
        ) {
            Ok(values) => self.display_return_values(values),
            Err(error) => Some(format!("Error: {error}")),
        };
        append_line(output, effects)
    }

    fn view_data(
        &mut self,
        address: AccountAddress,
        module: &ModuleId,
        resource: &IdentStr,
        type_args: Vec<TypeTag>,
    ) -> Result<String> {
        view_resource(self.session.storage(), address, module, resource, type_args)
    }

    fn handle_subcommand(&mut self, _: TaskInput<Self::Subcommand>) -> Result<Option<String>> {
        bail!("the MonoVM adapter defines no subcommands")
    }

    fn deserialize(&self, bytes: &[u8], layout: &MoveTypeLayout) -> Option<Value> {
        deserialize_value(self.session.storage(), bytes, layout)
    }
}

impl MonoVMTestAdapter<'_> {
    /// Reports GC count and committed writes when [`TestRunConfig::report_effects`] is set.
    /// Aborts report no writes; `RunError` results produce no report. MonoVM runs unmetered.
    fn effects_report(&self, result: &Result<RunReport, RunError>) -> Option<String> {
        if !self.run_config.report_effects {
            return None;
        }
        let report = result.as_ref().ok()?;
        Some(
            std::iter::once(format!("gc count: {}", report.gc_count))
                .chain(render_writes(&report.writes))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// Pairs successful outputs with their V1 layouts, or formats the failure
    /// with the task-specific `execution_error` function.
    fn run_result(
        &self,
        result: Result<RunOutcome, RunError>,
        execution_error: fn(&VMError, bool) -> anyhow::Error,
        verbose: bool,
    ) -> Result<SerializedReturnValues, String> {
        let debugging = self.run_config.vm_config.enable_debugging;
        let vm_error = match result {
            Ok(RunOutcome::Success { return_values }) => {
                return self
                    .serialized_return_values(return_values)
                    .map_err(|err| format!("{err:#}"))
            },
            Ok(RunOutcome::Aborted {
                code,
                message,
                location,
                offset,
                stack_trace,
            }) => {
                v1_vm_error(
                    MonoFailure::Abort {
                        code,
                        message,
                        location,
                        offset,
                        stack_trace: &stack_trace,
                    },
                    debugging,
                )
                .0
            },
            Err(RunError::Arguments(err)) => argument_error(err),
            Err(RunError::Vm(err)) => v1_vm_error(MonoFailure::Error(&err), debugging).0,
            Err(
                err @ (RunError::VmUnsupported(_) | RunError::Unsupported(_) | RunError::Commit(_)),
            ) => return Err(err.to_string()),
        };
        Err(execution_error(&vm_error, verbose).to_string())
    }

    /// Pairs each BCS return value with its V1 layout. Rejects decoding
    /// failures to prevent a panic in the renderer.
    fn serialized_return_values(
        &self,
        return_values: Vec<(TypeTag, Vec<u8>)>,
    ) -> Result<SerializedReturnValues> {
        let return_values = return_values
            .into_iter()
            .map(|(tag, bytes)| {
                let layout = type_layout(self.session.storage(), &tag)?;
                if self.deserialize(&bytes, &layout).is_none() {
                    bail!(
                        "the MonoVM adapter cannot render a return value of type `{}`: it does not \
                         decode under V1's layout",
                        tag.to_canonical_string()
                    );
                }
                Ok((bytes, layout))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(SerializedReturnValues {
            mutable_reference_outputs: vec![],
            return_values,
        })
    }
}

/// Resolves the task's perturbations. Adapter entry points cannot propagate a
/// configuration error separately from test output. Panicking keeps that error
/// out of the baseline.
fn run_perturb(explicit: Option<&str>) -> PerturbConfig {
    perturb::resolve(explicit).unwrap_or_else(|err| panic!("{err:#}"))
}

/// Rejects gas budgets when callers bypass `supports_source`. Unmetered
/// execution may not terminate where V1 stops with `OUT_OF_GAS`.
fn gas_budget_error(gas_budget: Option<u64>) -> Option<String> {
    gas_budget.map(|budget| {
        format!(
            "Error: the MonoVM adapter runs unmetered and cannot apply a gas budget of {budget}"
        )
    })
}

/// V1's `VMError` for an argument that does not fit the function.
fn argument_error(err: ArgumentError) -> VMError {
    let (status, message) = match &err {
        ArgumentError::CountMismatch { .. } => {
            (StatusCode::NUMBER_OF_ARGUMENTS_MISMATCH, err.to_string())
        },
        ArgumentError::Undecodable => (
            StatusCode::FAILED_TO_DESERIALIZE_ARGUMENT,
            "[VM] failed to deserialize argument".to_string(),
        ),
    };
    PartialVMError::new(status)
        .with_message(message)
        .finish(Location::Undefined)
}

/// Runs the transactional test at `path` on MonoVM against `baseline`.
pub fn run_transactional_test(
    config: TestRunConfig,
    path: &Path,
    baseline: &BaselineTarget,
) -> Result<(), Box<dyn std::error::Error>> {
    // Reports a `MONO_PERTURB` that does not parse or is refused as an error
    // rather than as a panic in the adapter.
    perturb::resolve(None)?;
    run_test_impl_with_baseline::<MonoVMTestAdapter>(
        config,
        path,
        precompiled_v2_stdlib(),
        baseline,
    )
}
