// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Compile, load, and run a request's calls against MonoMove.
//!
//! One request compiles its source bundle once and serves the modules from
//! an in-memory provider. Every call then runs in its own interpreter
//! context — the same isolation shape as one transaction per session — with
//! its own gas budget, over the global storage the calls before it committed,
//! so outcomes depend only on the request. Calls are placed and run through
//! the runtime's `CallBuilder`; this module contributes the compile step and
//! the orchestration only.

use crate::{
    marshal::{encode_bcs, parse_address, read_root_results},
    payload::{
        Call, CompileSpec, ExhaustedResource, Identity, Outcome, Request, Response, Stage, Value,
        PAYLOAD_VERSION,
    },
    storage::Storage,
};
use bytes::Bytes;
use codespan_reporting::term::termcolor::Buffer;
use legacy_move_compiler::{compiled_unit::CompiledUnit, shared::known_attributes::KnownAttribute};
use mono_move_aptos_state_view_providers::StateViewResourceProvider;
use mono_move_aptos_transaction_executor::production_natives;
use mono_move_core::{
    interner::{InternedIdentifier, InternedModuleId},
    types::EMPTY_TYPE_LIST,
    ExecutionErrorKind, GasMeter, Interner, VMInternalError, VMResult,
};
use mono_move_global_context::{ExecutionGuard, GlobalContext};
use mono_move_loader::{Loader, LoadingPolicy, LoweringPolicy, ModuleProvider};
use mono_move_runtime::{
    error::RuntimeError, CompletedCall, InterpreterContext, InterpreterOptions,
    ProductionNativeRegistry, RuntimeStatus,
};
use move_binary_format::{deserializer::DeserializerConfig, CompiledModule};
use move_bytecode_verifier::VerifierConfig;
use move_compiler_v2::Options;
use move_core_types::{account_address::AccountAddress, identifier::Identifier};
use move_model::metadata::LanguageVersion;
use std::{collections::HashMap, path::Path};

/// Size of the arena one call's storage reads are materialized into.
const RESOURCE_ARENA_BYTES: usize = 4 * 1024 * 1024;

/// The adapter's build identity, stamped by `build.rs`.
pub fn identity(abi: u32) -> Identity {
    Identity {
        abi,
        rustc: env!("LEAN_LINK_RUSTC").to_string(),
        profile: env!("LEAN_LINK_PROFILE").to_string(),
    }
}

/// In-memory module storage for one request's freshly compiled package.
///
/// Every module is its own package: a request compiles one bundle whose
/// members are published together, and nothing outside the bundle is
/// addressable.
pub struct InMemoryModuleProvider {
    module_bytes: HashMap<(AccountAddress, Identifier), Bytes>,
}

impl InMemoryModuleProvider {
    fn new() -> Self {
        Self {
            module_bytes: HashMap::new(),
        }
    }

    fn add_modules(&mut self, modules: &[CompiledModule]) {
        for module in modules {
            let id = module.self_id();
            let mut bytes = Vec::new();
            module
                .serialize(&mut bytes)
                .expect("module serialization should succeed");
            self.module_bytes
                .insert((id.address, id.name), Bytes::from(bytes));
        }
    }
}

impl ModuleProvider for InMemoryModuleProvider {
    fn get_module_bytes(&self, address: &AccountAddress, name: &str) -> VMResult<Option<Bytes>> {
        let Ok(identifier) = Identifier::new(name) else {
            return Ok(None);
        };
        Ok(self.module_bytes.get(&(*address, identifier)).cloned())
    }

    fn verify_module(&self, _module: &CompiledModule) -> VMResult<()> {
        // Modules come from the in-process compiler, which produces valid
        // bytecode; the loader still runs its own lowering checks.
        Ok(())
    }

    fn deserializer_config(&self) -> &DeserializerConfig {
        &DeserializerConfig::DEFAULT
    }

    fn verifier_config(&self) -> &VerifierConfig {
        &VerifierConfig::DEFAULT
    }
}

/// Runs one request to its response.
pub fn run_request(request: &Request, abi: u32) -> Response {
    let identity = identity(abi);
    let modules = match compile_modules(&request.compile) {
        Ok(modules) => modules,
        Err(message) => {
            return Response::uniform_error(request, &identity, Stage::Compile, message)
        },
    };
    let mut provider = InMemoryModuleProvider::new();
    provider.add_modules(&modules);

    let global_ctx = GlobalContext::with_num_execution_workers(1);
    let Some(guard) = global_ctx.try_execution_context(0) else {
        return Response::uniform_error(
            request,
            &identity,
            Stage::Internal,
            "failed to acquire execution guard 0".to_string(),
        );
    };
    let natives = production_natives();

    let mut storage = Storage::default();
    let outcomes = request
        .calls
        .iter()
        .map(
            |call| match run_call(&guard, natives, &provider, &storage, call) {
                Ok((outcome, after)) => {
                    if call.commit {
                        storage = after;
                    }
                    outcome
                },
                Err(outcome) => outcome,
            },
        )
        .collect();
    Response {
        version: PAYLOAD_VERSION,
        identity,
        outcomes,
    }
}

/// Runs one call in a fresh interpreter context over `storage`. A call that
/// returned comes with the storage it leaves; every other outcome is an `Err`,
/// and leaves the storage as it was.
fn run_call(
    guard: &ExecutionGuard<'_>,
    natives: &ProductionNativeRegistry,
    provider: &InMemoryModuleProvider,
    storage: &Storage,
    call: &Call,
) -> Result<(Outcome, Storage), Outcome> {
    let abi_error = |message| Outcome::Error {
        stage: Stage::Abi,
        message,
    };
    let run_error = |message| Outcome::Error {
        stage: Stage::Run,
        message,
    };
    let (address, module_name, function_name) =
        parse_function(&call.function).ok_or_else(|| {
            abi_error(format!(
                "function reference {:?} is not `0x…::module::function`",
                call.function
            ))
        })?;
    // The runtime points a `&signer` parameter at the caller's address, so the
    // addresses outlive the call.
    let signers = call
        .args
        .iter()
        .map(|arg| match arg {
            Value::Signer { address } => parse_address(address).map(Some),
            _ => Ok(None),
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(abi_error)?;

    let resources =
        StateViewResourceProvider::new_with_arena_size(guard, storage, RESOURCE_ARENA_BYTES);
    let loader = Loader::new_with_policy(
        guard,
        provider,
        LoadingPolicy::Lazy(LoweringPolicy::Lazy),
        natives,
    );
    let gas_meter = GasMeter::new(call.limits.gas);
    let mut options = InterpreterOptions::default();
    if let Some(heap_size) = call.limits.heap {
        options.heap_size = heap_size;
    }
    let mut interp =
        InterpreterContext::new_with_options(loader, gas_meter, &resources, natives, options);

    let module_id = guard.module_id_of(&address, module_name.as_ident_str());
    let function_id = guard.identifier_of(function_name.as_ident_str());
    let (values, gas_used, gc_count) = {
        let completed = place_and_run(
            &mut interp,
            guard,
            module_id,
            function_id,
            &signers,
            &call.args,
        )?;
        match completed.status().clone() {
            RuntimeStatus::Success => (
                read_root_results(guard, &completed).map_err(run_error)?,
                call.limits
                    .gas
                    .saturating_sub(completed.interpreter().gas_balance()),
                completed.interpreter().gc_count(),
            ),
            RuntimeStatus::Aborted {
                code,
                message,
                location,
                ..
            } => {
                return Err(Outcome::Aborted {
                    code,
                    location: Some(location.to_string()),
                    message,
                })
            },
        }
    };
    let effects = interp.finish().map_err(|error| run_error_outcome(&error))?;
    let after = storage.after(&effects, guard).map_err(run_error)?;
    let outcome = Outcome::Returned {
        values,
        state: after.resources(),
        gas_used,
        gc_count,
    };
    Ok((outcome, after))
}

/// Loads `module_id::function_id`, places `args` on it, and runs it.
/// `signers` holds the address of each argument that is a signer.
fn place_and_run<'a, 'guard>(
    interp: &'a mut InterpreterContext<'guard>,
    guard: &ExecutionGuard<'_>,
    module_id: InternedModuleId,
    function_id: InternedIdentifier,
    signers: &'a [Option<AccountAddress>],
    args: &[Value],
) -> Result<CompletedCall<'a, 'guard>, Outcome> {
    let failed = |error: VMInternalError| run_error_outcome(&error);
    let func = interp
        .load_function(module_id, function_id, EMPTY_TYPE_LIST)
        .map_err(failed)?;
    let mut call = interp.build_call(func).map_err(failed)?;
    let params = call.param_tys().to_vec();
    if params.len() != args.len() {
        return Err(Outcome::Error {
            stage: Stage::Abi,
            message: format!(
                "the function takes {} arguments, not {}",
                params.len(),
                args.len()
            ),
        });
    }
    for ((arg, signer), ty) in args.iter().zip(signers).zip(params) {
        match signer {
            Some(address) => call.signer(address).map_err(failed)?,
            None => {
                let bytes = encode_bcs(guard, arg, ty).map_err(|message| Outcome::Error {
                    stage: Stage::Abi,
                    message,
                })?;
                call.arg_bcs(&bytes).map_err(failed)?;
            },
        }
    }
    call.run().map_err(|error| failed(error.into()))
}

/// Classifies a failed MonoVM run by whether its error is a program outcome.
fn run_error_outcome(error: &VMInternalError) -> Outcome {
    if let Some(RuntimeError::OutOfHeapMemory { .. }) = error.downcast_ref::<RuntimeError>() {
        return Outcome::Exhausted {
            resource: ExhaustedResource::Heap,
        };
    }
    // Preserve errors that describe program behavior as comparable outcomes.
    match error.kind() {
        ExecutionErrorKind::OutOfGas => Outcome::Exhausted {
            resource: ExhaustedResource::Gas,
        },
        // These kinds cover program failures such as invalid arithmetic,
        // invalid indexing, missing resources, and structural limits.
        kind
        @ (ExecutionErrorKind::InvalidOperation | ExecutionErrorKind::RuntimeLimitExceeded) => {
            Outcome::Failed {
                failure: kind.to_string(),
                message: format!("{error}"),
            }
        },
        // Linking failures are invalid requests, invariant violations are VM
        // bugs, interrupts come from outside the program, and placeholders
        // make no claim about program behavior.
        ExecutionErrorKind::LinkingError
        | ExecutionErrorKind::InvariantViolation
        | ExecutionErrorKind::Interrupted
        | ExecutionErrorKind::Placeholder => Outcome::Error {
            stage: Stage::Run,
            message: format!("{error}"),
        },
    }
}

/// Parses `0x…::module::function`.
fn parse_function(text: &str) -> Option<(AccountAddress, Identifier, Identifier)> {
    let mut parts = text.split("::");
    let address = parts.next()?;
    let module = parts.next()?;
    let function = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let address = AccountAddress::from_hex_literal(address).ok()?;
    let module = Identifier::new(module).ok()?;
    let function = Identifier::new(function).ok()?;
    Some((address, module, function))
}

/// Compiles the request's source bundle into its modules, injecting the
/// Move stdlib as dependencies, following the mono-move testsuite's compile
/// path.
fn compile_modules(spec: &CompileSpec) -> Result<Vec<CompiledModule>, String> {
    let language_version = match spec.language {
        2 => LanguageVersion::latest_stable(),
        other => return Err(format!("unsupported language version {other}; expected 2")),
    };
    let tmp_dir = tempfile::tempdir().map_err(|e| format!("failed to create temp dir: {e}"))?;
    let sources = spec
        .sources
        .iter()
        .map(|source| stage_source(&tmp_dir, source))
        .collect::<Result<Vec<_>, _>>()?;
    let dependencies = aptos_move_stdlib::move_stdlib_files();
    let mut named_address_mapping = aptos_move_stdlib::move_stdlib_named_addresses_strings();
    named_address_mapping.extend(
        spec.addresses
            .iter()
            .map(|(name, address)| format!("{name}={address}")),
    );
    run_compiler(Options {
        sources,
        dependencies,
        named_address_mapping,
        known_attributes: KnownAttribute::get_all_attribute_names().clone(),
        language_version: Some(language_version),
        ..Options::default()
    })
}

/// Writes one source file into the staging directory.
fn stage_source(
    tmp_dir: &tempfile::TempDir,
    source: &crate::payload::SourceFile,
) -> Result<String, String> {
    let path = Path::new(tmp_dir.path()).join(&source.name);
    std::fs::write(&path, &source.text)
        .map_err(|e| format!("failed to stage source {name}: {e}", name = source.name))?;
    Ok(path.to_string_lossy().into_owned())
}

/// Runs the v2 compiler and collects the produced modules, scripts dropped.
fn run_compiler(options: Options) -> Result<Vec<CompiledModule>, String> {
    let mut errors = Buffer::no_color();
    let result = {
        let mut emitter = options.error_emitter(&mut errors);
        move_compiler_v2::run_move_compiler(emitter.as_mut(), options)
    };
    let (_env, units) = result.map_err(|e| {
        format!(
            "Move compilation failed:\n{e:#}\n{}",
            String::from_utf8_lossy(&errors.into_inner())
        )
    })?;
    Ok(units
        .into_iter()
        .filter_map(|unit| match unit.into_compiled_unit() {
            CompiledUnit::Module(m) => Some(m.module),
            CompiledUnit::Script(_) => None,
        })
        .collect())
}
