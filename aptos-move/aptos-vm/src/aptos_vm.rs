// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    block_executor::AptosVMBlockExecutorWrapper,
    counters::*,
    data_cache::{AsMoveResolver, StorageAdapter},
    errors::{discarded_output, expect_only_successful_execution},
    function_usage::{
        finish_transaction_usage, get_function_usage_sink, new_transaction_calls_handle,
        FunctionUsageSink, FunctionUsageTraceRecorder,
    },
    gas::{check_gas, make_prod_gas_meter, make_prod_gas_meter_impl},
    keyless_validation,
    move_vm_ext::{
        session::{
            user_transaction_sessions::{
                abort_hook::AbortHookSession,
                epilogue::EpilogueSession,
                prologue::PrologueSession,
                session_change_sets::{SystemSessionChangeSet, UserSessionChangeSet},
                user::UserSession,
            },
            view_with_change_set::ExecutorViewWithChangeSet,
        },
        AptosMoveResolver, AsExecutorView, AsResourceGroupView, SessionExt, SessionId,
        UserTransactionContext,
    },
    sharded_block_executor::{executor_client::ExecutorClient, ShardedBlockExecutor},
    system_module_names::*,
    transaction_metadata::TransactionMetadata,
    transaction_validation,
    verifier::{
        framework_call_validation, native_validation, resource_groups, transaction_arg_validation,
        view_function,
    },
    VMBlockExecutor, VMValidator,
};
use aptos_block_executor::{
    code_cache_global_manager::AptosModuleCacheManager,
    txn_commit_hook::NoOpTransactionCommitHook,
    txn_provider::{default::DefaultTxnProvider, TxnProvider},
};
use aptos_crypto::HashValue;
use aptos_framework_natives::code::PublishRequest;
use aptos_gas_algebra::{Gas, GasQuantity, NumBytes, Octa};
use aptos_gas_meter::{AptosGasMeter, GasAlgebra, StandardGasAlgebra, StandardGasMeter};
use aptos_gas_schedule::{
    gas_feature_versions::{self, RELEASE_V1_10, RELEASE_V1_27, RELEASE_V1_38, RELEASE_V1_50},
    AptosGasParameters, VMGasParameters,
};
use aptos_logger::{enabled, prelude::*, Level};
use aptos_memory_usage_tracker::{MemoryAlgebra, MemoryTrackedGasMeterImpl};
use aptos_metrics_core::IntCounterVecHelper;
#[cfg(any(test, feature = "testing"))]
use aptos_types::state_store::StateViewId;
use aptos_types::{
    account_config::{self, new_block_event_key, AccountResource},
    block_executor::{
        config::{
            BlockExecutorConfig, BlockExecutorConfigFromOnchain, BlockExecutorLocalConfig,
            BlockExecutorModuleCacheLocalConfig,
        },
        partitioner::PartitionedTransactions,
        transaction_slice_metadata::TransactionSliceMetadata,
    },
    block_metadata::BlockMetadata,
    block_metadata_ext::BlockMetadataExt,
    chain_id::ChainId,
    contract_event::ContractEvent,
    decryption::BlockTxnDecryptionKey,
    fee_statement::FeeStatement,
    function_info::FunctionInfo,
    move_utils::as_move_value::AsMoveValue,
    on_chain_config::{FeatureFlag, Features, TimedFeatureFlag, TimedFeatures},
    randomness::{PerBlockRandomness, Randomness},
    state_store::{state_key::StateKey, StateView, TStateView},
    transaction::{
        authenticator::{
            AbstractAuthenticationData, AccountAuthenticator, AnyPublicKey, AnySignature,
            AuthenticationProof, TransactionAuthenticator,
        },
        block_epilogue::{BlockEpiloguePayload, FeeDistribution},
        signature_verified_transaction::SignatureVerifiedTransaction,
        AuxiliaryInfo, BlockExecutionResult, EntryFunction, ExecutionError, ExecutionStatus,
        ModuleBundle, MultisigTransactionPayload, ReplayProtector, Script, SignedTransaction,
        Transaction, TransactionArgument, TransactionExecutableRef, TransactionExtraConfig,
        TransactionOutput, TransactionPayload, TransactionStatus, TxnLimitsRequest,
        VMValidatorResult, ViewFunctionOutput, WriteSetPayload,
    },
    vm::module_metadata::{
        get_compilation_metadata, get_metadata, get_randomness_annotation_for_entry_function,
        verify_module_metadata_for_module_publishing,
    },
    vm_status::{AbortLocation, StatusCode, VMStatus},
    write_set::WriteOp,
};
use aptos_vm_environment::environment::AptosEnvironment;
use aptos_vm_logging::{
    alert, log_schema::AdapterLogSchema, prelude::CRITICAL_ERRORS, speculative_error,
    speculative_log,
};
use aptos_vm_types::{
    abstract_write_op::AbstractResourceWriteOp,
    change_set::{
        create_vm_change_set_with_module_write_set_when_delayed_field_optimization_disabled,
        ChangeSetInterface, VMChangeSet,
    },
    module_and_script_storage::{
        code_storage::AptosCodeStorage, module_storage::AptosModuleStorage, AsAptosCodeStorage,
    },
    module_write_set::ModuleWriteSet,
    output::VMOutput,
    resolver::{
        BlockSynchronizationKillSwitch, ExecutorView, NoopBlockSynchronizationKillSwitch,
        ResourceGroupView,
    },
    storage::{change_set_configs::ChangeSetConfigs, StorageGasParameters},
};
use claims::assert_err;
use fail::fail_point;
use move_binary_format::{
    access::{ModuleAccess, ScriptAccess},
    compatibility::Compatibility,
    deserializer::DeserializerConfig,
    errors::{Location, PartialVMError, PartialVMResult, VMError, VMResult},
    file_format::CompiledScript,
    file_format_common::{VERSION_5, VERSION_MIN},
    CompiledModule,
};
use move_core_types::{
    account_address::AccountAddress,
    identifier::Identifier,
    language_storage::{ModuleId, StructTag, TypeTag},
    move_resource::MoveStructType,
    transaction_argument::convert_txn_args,
    value::{serialize_values, MoveTypeLayout, MoveValue},
    vm_status::{
        sub_status::unknown_invariant_violation,
        StatusCode::{ACCOUNT_AUTHENTICATION_GAS_LIMIT_EXCEEDED, OUT_OF_GAS},
        StatusType,
    },
};
use move_vm_metrics::{Timer, VM_TIMER};
use move_vm_runtime::{
    check_dependencies_and_charge_gas, dispatch_loader,
    execution_tracing::{FullTraceRecorder, NoOpTraceRecorder, TraceRecorder},
    logging::expect_no_verification_errors,
    module_traversal::{TraversalContext, TraversalStorage},
    InstantiatedFunctionLoader, LegacyLoaderConfig, ModuleStorage, RuntimeEnvironment,
    ScriptLoader, WithRuntimeEnvironment,
};
use move_vm_types::gas::{DependencyKind, GasMeter, UnmeteredGasMeter};
use num_cpus;
use once_cell::sync::OnceCell;
use rand::RngCore;
use std::{
    cmp::{max, min},
    collections::{BTreeMap, BTreeSet},
    marker::Sync,
    str::FromStr,
    sync::Arc,
};

static EXECUTION_CONCURRENCY_LEVEL: OnceCell<usize> = OnceCell::new();
static BLOCKSTM_V2_ENABLED: OnceCell<bool> = OnceCell::new();
static NUM_EXECUTION_SHARD: OnceCell<usize> = OnceCell::new();
static NUM_PROOF_READING_THREADS: OnceCell<usize> = OnceCell::new();
static DISCARD_FAILED_BLOCKS: OnceCell<bool> = OnceCell::new();
static PROCESSED_TRANSACTIONS_DETAILED_COUNTERS: OnceCell<bool> = OnceCell::new();
static ENABLE_PRE_WRITE: OnceCell<bool> = OnceCell::new();

macro_rules! deprecated_module_bundle {
    () => {
        VMStatus::error(
            StatusCode::FEATURE_UNDER_GATING,
            Some("Module bundle payload has been removed".to_string()),
        )
    };
}

macro_rules! unwrap_or_discard {
    ($res:expr) => {
        match $res {
            Ok(s) => s,
            Err(e) => {
                // covers both VMStatus itself and VMError which can convert to VMStatus
                let s: VMStatus = e.into();

                let o = discarded_output(s.status_code());
                return (s, o);
            },
        }
    };
}

macro_rules! dispatch_transaction_arg_validation {
    (
        $session:ident,
        $loader:expr,
        $gas_meter:expr,
        $traversal_context:expr,
        $serialized_signers:ident,
        $args:expr,
        $function:expr,
        $struct_constructors_enabled:expr,
    ) => {
        if move_vm_runtime::StructDefinitionLoader::is_lazy_loading_enabled($loader) {
            transaction_arg_validation::validate_combine_signer_and_txn_args(
                $session,
                $loader,
                $gas_meter,
                $traversal_context,
                $serialized_signers,
                $args,
                $function,
                $struct_constructors_enabled,
            )
        } else {
            let traversal_storage = TraversalStorage::new();
            transaction_arg_validation::validate_combine_signer_and_txn_args(
                $session,
                $loader,
                &mut UnmeteredGasMeter,
                &mut TraversalContext::new(&traversal_storage),
                $serialized_signers,
                $args,
                $function,
                $struct_constructors_enabled,
            )
        }
    };
}

pub(crate) struct SerializedSigners {
    senders: Vec<Vec<u8>>,
    fee_payer: Option<Vec<u8>>,
}

impl SerializedSigners {
    pub fn new(senders: Vec<Vec<u8>>, fee_payer: Option<Vec<u8>>) -> Self {
        Self { senders, fee_payer }
    }

    pub fn sender(&self) -> Vec<u8> {
        self.senders[0].clone()
    }

    pub fn senders(&self) -> Vec<Vec<u8>> {
        self.senders.clone()
    }

    pub fn fee_payer(&self) -> Option<Vec<u8>> {
        self.fee_payer.clone()
    }
}

pub(crate) fn serialized_signer(account_address: &AccountAddress) -> Vec<u8> {
    MoveValue::Signer(*account_address)
        .simple_serialize()
        .unwrap()
}

pub(crate) fn get_system_transaction_output(
    session: SessionExt<impl AptosMoveResolver>,
    module_storage: &impl AptosModuleStorage,
    change_set_configs: &ChangeSetConfigs,
) -> Result<VMOutput, VMStatus> {
    let change_set = session.finish(change_set_configs, module_storage)?;

    Ok(VMOutput::new(
        change_set,
        ModuleWriteSet::empty(),
        FeeStatement::zero(),
        TransactionStatus::Keep(ExecutionStatus::Success),
    ))
}

pub(crate) fn get_or_vm_startup_failure<'a, T>(
    gas_params: &'a Result<T, String>,
    log_context: &AdapterLogSchema,
) -> Result<&'a T, VMStatus> {
    gas_params.as_ref().map_err(|err| {
        let msg = format!("VM Startup Failed. {}", err);
        speculative_error!(log_context, msg.clone());
        VMStatus::error(StatusCode::VM_STARTUP_FAILURE, Some(msg))
    })
}

/// Checks if a given transaction is a governance proposal by checking if it has one of the
/// approved execution hashes.

pub struct AptosVM {
    is_simulation: bool,
    env: AptosEnvironment,
    /// Opt-in off-chain function-usage observer, captured when this VM is constructed.
    function_usage: Option<Arc<dyn FunctionUsageSink>>,
    /// If true, user payloads are allowed not to run extra checks and instead trace execution. If
    /// so, Block-STM replays the trace and performs these checks at post-commit time once. Note
    /// that checks might still be performed in-place based on a heuristic such as payload type.
    async_runtime_checks_enabled: bool,
}

impl AptosVM {
    /// Creates a new VM instance based on the runtime environment. The VM can then be used by
    /// block executor to create multiple tasks sharing the same execution configurations extracted
    /// from the environment.
    pub fn new(env: &AptosEnvironment) -> Self {
        Self {
            is_simulation: false,
            env: env.clone(),
            function_usage: get_function_usage_sink(),
            // There is no tracing by default because it can only be done if there is access to
            // Block-STM.
            async_runtime_checks_enabled: false,
        }
    }

    /// Creates the VM for Block-STM worker's to use.
    pub fn new_for_block_executor(
        env: &AptosEnvironment,
        async_runtime_checks_enabled: bool,
    ) -> Self {
        let mut vm = Self::new(env);
        vm.async_runtime_checks_enabled = async_runtime_checks_enabled;
        vm
    }

    pub fn new_session<'r, R: AptosMoveResolver>(
        &self,
        resolver: &'r R,
        session_id: SessionId,
        user_transaction_context_opt: Option<UserTransactionContext>,
    ) -> SessionExt<'r, R> {
        SessionExt::new(
            session_id,
            self.env.chain_id(),
            self.env.features(),
            self.env.vm_config(),
            user_transaction_context_opt,
            resolver,
        )
    }

    #[inline(always)]
    pub(crate) fn features(&self) -> &Features {
        self.env.features()
    }

    #[inline(always)]
    pub(crate) fn timed_features(&self) -> &TimedFeatures {
        self.env.timed_features()
    }

    #[inline(always)]
    fn deserializer_config(&self) -> &DeserializerConfig {
        &self.env.vm_config().deserializer_config
    }

    #[inline(always)]
    fn chain_id(&self) -> ChainId {
        self.env.chain_id()
    }

    #[inline(always)]
    pub(crate) fn gas_feature_version(&self) -> u64 {
        self.env.gas_feature_version()
    }

    #[inline(always)]
    pub(crate) fn gas_params(
        &self,
        log_context: &AdapterLogSchema,
    ) -> Result<&AptosGasParameters, VMStatus> {
        get_or_vm_startup_failure(self.env.gas_params(), log_context)
    }

    #[inline(always)]
    pub(crate) fn storage_gas_params(
        &self,
        log_context: &AdapterLogSchema,
    ) -> Result<&StorageGasParameters, VMStatus> {
        get_or_vm_startup_failure(self.env.storage_gas_params(), log_context)
    }

    #[inline(always)]
    pub fn runtime_environment(&self) -> &RuntimeEnvironment {
        self.env.runtime_environment()
    }

    #[inline(always)]
    pub fn environment(&self) -> AptosEnvironment {
        self.env.clone()
    }

    /// Returns true if runtime checks for this transaction should be performed asynchronously,
    /// that is:
    ///   1. a trace is collected first, during execution,
    ///   2. runtime checks are done during post-commit hook in Block-STM.
    ///
    /// The returned value is based on a heuristic that determines if the optimization will have
    /// performance benefits for this specific transaction. Currently, checks are delayed to post-
    /// commit time if
    ///   - Runtime checks are allowed to be performed done during post-commit hook, and
    ///   - transaction is a script, or its payload is an entry function defined at non-special
    ///     (i.e., untrusted) address.
    fn should_perform_async_runtime_checks_for_txn(&self, txn: &SignedTransaction) -> bool {
        self.async_runtime_checks_enabled
            && match txn.payload().executable_ref() {
                Ok(TransactionExecutableRef::Script(_)) => {
                    // For now, always delay checks for scripts.
                    true
                },
                Ok(TransactionExecutableRef::EntryFunction(f)) => {
                    // Perform in-place checks for entry functions at special addresses (e.g.,
                    // framework code at 0x1) and not asynchronously.
                    //
                    // Rationale:
                    // Special addresses contain trusted code. With the trusted code optimization,
                    // type checks are disabled entirely, so async replay would only add overhead
                    // (recording and replaying) without providing validation benefits. This is a
                    // heuristic: if the entrypoint is trusted, most called functions are likely
                    // trusted. While closures may call untrusted code, being conservative here
                    // avoids unnecessary overhead in the common case.
                    !f.module().address().is_special()
                },
                Ok(TransactionExecutableRef::Empty)
                | Ok(TransactionExecutableRef::Encrypted)
                | Err(_) => false,
            }
    }

    /// Rejects authenticator/signature variants whose feature flag is not yet
    /// enabled. Called from both mempool validation and the execution paths.
    fn check_authenticator_features(
        &self,
        authenticator: &TransactionAuthenticator,
    ) -> Result<(), VMStatus> {
        if !self
            .features()
            .is_enabled(FeatureFlag::SINGLE_SENDER_AUTHENTICATOR)
        {
            if let TransactionAuthenticator::SingleSender { .. } = authenticator {
                return Err(VMStatus::error(StatusCode::FEATURE_UNDER_GATING, None));
            }
        }
        self.check_ml_dsa_44_public_keys(authenticator)?;

        let webauthn_enabled = self.features().is_enabled(FeatureFlag::WEBAUTHN_SIGNATURE);
        let slh_dsa_enabled = self
            .features()
            .is_enabled(FeatureFlag::SLH_DSA_SHA2_128S_SIGNATURE);
        let ml_dsa_44_enabled = self.features().is_enabled(FeatureFlag::ML_DSA_44_SIGNATURE);
        if !webauthn_enabled || !slh_dsa_enabled || !ml_dsa_44_enabled {
            let sk_authenticators = authenticator
                .to_single_key_authenticators()
                .map_err(|_| VMStatus::error(StatusCode::INVALID_SIGNATURE, None))?;
            for auth in &sk_authenticators {
                if !webauthn_enabled && matches!(auth.signature(), AnySignature::WebAuthn { .. }) {
                    return Err(VMStatus::error(StatusCode::FEATURE_UNDER_GATING, None));
                }
                if !slh_dsa_enabled
                    && matches!(auth.signature(), AnySignature::SlhDsa_Sha2_128s { .. })
                {
                    return Err(VMStatus::error(StatusCode::FEATURE_UNDER_GATING, None));
                }
                if !ml_dsa_44_enabled && matches!(auth.signature(), AnySignature::MlDsa44 { .. }) {
                    return Err(VMStatus::error(StatusCode::FEATURE_UNDER_GATING, None));
                }
            }
        }

        Ok(())
    }

    /// While `ML_DSA_44_SIGNATURE` is off, rejects every ML-DSA-44 public key, including keys
    /// that do not sign: a MultiKey authenticator carries all keys in its set, and nodes on
    /// releases without ML-DSA-44 cannot decode them.
    fn check_ml_dsa_44_public_keys(
        &self,
        authenticator: &TransactionAuthenticator,
    ) -> Result<(), VMStatus> {
        if self.features().is_enabled(FeatureFlag::ML_DSA_44_SIGNATURE) {
            return Ok(());
        }
        let is_ml_dsa_44 = |key: &AnyPublicKey| matches!(key, AnyPublicKey::MlDsa44 { .. });
        let has_ml_dsa_44_key = authenticator
            .all_signers()
            .iter()
            .any(|signer| match signer {
                AccountAuthenticator::SingleKey { authenticator } => {
                    is_ml_dsa_44(authenticator.public_key())
                },
                AccountAuthenticator::MultiKey { authenticator } => authenticator
                    .public_keys()
                    .public_keys()
                    .iter()
                    .any(is_ml_dsa_44),
                AccountAuthenticator::Ed25519 { .. }
                | AccountAuthenticator::MultiEd25519 { .. }
                | AccountAuthenticator::NoAccountAuthenticator
                | AccountAuthenticator::Abstract { .. } => false,
            });
        if has_ml_dsa_44_key {
            return Err(VMStatus::error(StatusCode::FEATURE_UNDER_GATING, None));
        }
        Ok(())
    }

    /// Sets execution concurrency level when invoked the first time.
    pub fn set_concurrency_level_once(mut concurrency_level: usize) {
        concurrency_level = min(concurrency_level, num_cpus::get());
        // Only the first call succeeds, due to OnceCell semantics.
        EXECUTION_CONCURRENCY_LEVEL.set(concurrency_level).ok();
    }

    /// Initialize the dedicated rayon pool used by Move natives that spawn
    /// rayon work (e.g. multi-scalar-mul, pairings). Only the first call
    /// succeeds; subsequent calls are ignored.
    pub fn init_native_rayon_pool_once(num_threads: usize) {
        aptos_native_interface::init_native_rayon_pool(num_threads).ok();
    }

    /// Get the concurrency level if already set, otherwise return default 1
    /// (sequential execution).
    ///
    /// The concurrency level is fixed to 1 if gas profiling is enabled.
    pub fn get_concurrency_level() -> usize {
        match EXECUTION_CONCURRENCY_LEVEL.get() {
            Some(concurrency_level) => *concurrency_level,
            None => 1,
        }
    }

    /// Sets blockstm v2 enabled flag when invoked the first time.
    pub fn set_blockstm_v2_enabled_once(blockstm_v2_enabled: bool) {
        // Only the first call succeeds, due to OnceCell semantics.
        BLOCKSTM_V2_ENABLED.set(blockstm_v2_enabled).ok();
    }

    /// Get the blockstm v2 enabled flag if already set, otherwise return default (false)
    pub fn get_blockstm_v2_enabled() -> bool {
        match BLOCKSTM_V2_ENABLED.get() {
            Some(blockstm_v2_enabled) => *blockstm_v2_enabled,
            None => false,
        }
    }

    /// Sets enable_pre_write flag when invoked the first time.
    pub fn set_enable_pre_write_once(enable_pre_write: bool) {
        // Only the first call succeeds, due to OnceCell semantics.
        ENABLE_PRE_WRITE.set(enable_pre_write).ok();
    }

    /// Get the enable_pre_write flag if already set, otherwise return default (true)
    pub fn get_enable_pre_write() -> bool {
        match ENABLE_PRE_WRITE.get() {
            Some(enable_pre_write) => *enable_pre_write,
            None => true,
        }
    }

    pub fn set_num_shards_once(mut num_shards: usize) {
        num_shards = max(num_shards, 1);
        // Only the first call succeeds, due to OnceCell semantics.
        NUM_EXECUTION_SHARD.set(num_shards).ok();
    }

    pub fn get_num_shards() -> usize {
        match NUM_EXECUTION_SHARD.get() {
            Some(num_shards) => *num_shards,
            None => 1,
        }
    }

    /// Sets runtime config when invoked the first time.
    pub fn set_discard_failed_blocks(enable: bool) {
        // Only the first call succeeds, due to OnceCell semantics.
        DISCARD_FAILED_BLOCKS.set(enable).ok();
    }

    /// Get the discard failed blocks flag if already set, otherwise return default (false)
    pub fn get_discard_failed_blocks() -> bool {
        match DISCARD_FAILED_BLOCKS.get() {
            Some(enable) => *enable,
            None => false,
        }
    }

    /// Sets the # of async proof reading threads.
    pub fn set_num_proof_reading_threads_once(mut num_threads: usize) {
        // TODO(grao): Do more analysis to tune this magic number.
        num_threads = min(num_threads, 256);
        // Only the first call succeeds, due to OnceCell semantics.
        NUM_PROOF_READING_THREADS.set(num_threads).ok();
    }

    /// Returns the # of async proof reading threads if already set, otherwise return default value
    /// (32).
    pub fn get_num_proof_reading_threads() -> usize {
        match NUM_PROOF_READING_THREADS.get() {
            Some(num_threads) => *num_threads,
            None => 32,
        }
    }

    /// Sets additional details in counters when invoked the first time.
    pub fn set_processed_transactions_detailed_counters() {
        // Only the first call succeeds, due to OnceCell semantics.
        PROCESSED_TRANSACTIONS_DETAILED_COUNTERS.set(true).ok();
    }

    /// Get whether we should capture additional details in counters
    pub fn get_processed_transactions_detailed_counters() -> bool {
        match PROCESSED_TRANSACTIONS_DETAILED_COUNTERS.get() {
            Some(value) => *value,
            None => false,
        }
    }

    /// Returns the internal gas schedule if it has been loaded, or an error if it hasn't.
    #[cfg(any(test, feature = "testing"))]
    pub fn gas_params_for_test(&self) -> Result<&AptosGasParameters, VMStatus> {
        let log_context = AdapterLogSchema::new(StateViewId::Miscellaneous, 0);
        self.gas_params(&log_context)
    }

    pub fn as_move_resolver<'r, R: ExecutorView>(
        &self,
        executor_view: &'r R,
    ) -> StorageAdapter<'r, R> {
        StorageAdapter::new_with_config(
            executor_view,
            self.gas_feature_version(),
            self.features(),
            None,
        )
    }

    pub fn as_move_resolver_with_group_view<'r, R: ExecutorView + ResourceGroupView>(
        &self,
        executor_view: &'r R,
    ) -> StorageAdapter<'r, R> {
        StorageAdapter::new_with_config(
            executor_view,
            self.gas_feature_version(),
            self.features(),
            Some(executor_view),
        )
    }

    fn fee_statement_from_gas_meter(
        txn_data: &TransactionMetadata,
        gas_meter: &impl AptosGasMeter,
        storage_fee_refund: u64,
    ) -> FeeStatement {
        // Authentication surcharges are included in gas_used through the gas balance.
        let gas_used = Self::gas_used(txn_data.max_gas_amount(), gas_meter);
        FeeStatement::builder()
            .total_charge_gas_units(gas_used)
            .execution_gas_units(u64::from(gas_meter.execution_gas_used()))
            .io_gas_units(u64::from(gas_meter.io_gas_used()))
            .storage_fee_octas(u64::from(gas_meter.storage_fee_used()))
            .storage_fee_refund_octas(storage_fee_refund)
            .build()
    }

    pub(crate) fn failed_transaction_cleanup(
        &self,
        prologue_session_change_set: SystemSessionChangeSet,
        error_vm_status: VMStatus,
        gas_meter: &mut impl AptosGasMeter,
        txn_data: &TransactionMetadata,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        serialized_signers: &SerializedSigners,
        log_context: &AdapterLogSchema,
        change_set_configs: &ChangeSetConfigs,
        traversal_context: &mut TraversalContext,
    ) -> (VMStatus, VMOutput) {
        if self.gas_feature_version() >= 12 {
            // Check if the gas meter's internal counters are consistent.
            //
            // Since we are already in the failure epilogue, there is not much we can do
            // other than logging the inconsistency.
            //
            // This is a tradeoff. We have to either
            //   1. Continue to calculate the gas cost based on the numbers we have.
            //   2. Discard the transaction.
            //
            // Option (2) does not work, since it would enable DoS attacks.
            // Option (1) is not ideal, but optimistically, it should allow the network
            // to continue functioning, less the transactions that run into this problem.
            if let Err(err) = gas_meter.algebra().check_consistency() {
                println!(
                    "[aptos-vm][gas-meter][failure-epilogue] {}",
                    err.message()
                        .unwrap_or("No message found -- this should not happen.")
                );
            }
        }

        let txn_status = TransactionStatus::from_vm_status(
            error_vm_status.clone(),
            self.features(),
            self.gas_feature_version() >= RELEASE_V1_38,
        );

        match txn_status {
            TransactionStatus::Keep(status) => {
                // The transaction should be kept. Run the appropriate post transaction workflows
                // including epilogue. This runs a new session that ignores any side effects that
                // might abort the execution (e.g., spending additional funds needed to pay for
                // gas). Even if the previous failure occurred while running the epilogue, it
                // should not fail now. If it somehow fails here, there is no choice but to
                // discard the transaction.
                let output = self
                    .finish_aborted_transaction(
                        prologue_session_change_set,
                        gas_meter,
                        txn_data,
                        resolver,
                        module_storage,
                        serialized_signers,
                        status,
                        log_context,
                        change_set_configs,
                        traversal_context,
                    )
                    .unwrap_or_else(|status| discarded_output(status.status_code()));
                (error_vm_status, output)
            },
            TransactionStatus::Discard(status_code) => {
                let discarded_output = discarded_output(status_code);
                (error_vm_status, discarded_output)
            },
            TransactionStatus::Retry => unreachable!(),
        }
    }

    fn inject_abort_info_if_available(
        &self,
        module_storage: &impl AptosModuleStorage,
        traversal_context: &TraversalContext,
        log_context: &AdapterLogSchema,
        status: ExecutionStatus,
    ) -> ExecutionStatus {
        if let ExecutionStatus::MoveAbort {
            location: AbortLocation::Module(module_id),
            code,
            info: current_info,
        } = status
        {
            // Note: in general, this module should have been charged for (because the location is
            // set). This cannot be enforced though, so the best option is to perform unmetered
            // access in any case to get a consistent error message. In case it was not metered,
            // log an error.
            if self.features().is_lazy_loading_enabled()
                && traversal_context
                    .check_is_special_or_visited(module_id.address(), module_id.name())
                    .is_err()
            {
                alert!(
                    *log_context,
                    "Unmetered metadata access for {}::{} when injecting abort info",
                    module_id.address(),
                    module_id.name()
                );
            }

            let mut info = module_storage
                .unmetered_get_deserialized_module(module_id.address(), module_id.name())
                .ok()
                .flatten()
                .and_then(|module| get_metadata(&module.metadata))
                .and_then(|m| {
                    if self
                        .features()
                        .is_enabled(FeatureFlag::VM_BINARY_FORMAT_V10)
                    {
                        m.extract_abort_info(code)
                    } else {
                        m.extract_abort_info_legacy(code)
                    }
                });

            // If the abort had a message, override the description with the message.
            if let Some(mut current_info) = current_info {
                if let Some(info) = info {
                    current_info.reason_name = info.reason_name;
                }
                info = Some(current_info);
            }

            ExecutionStatus::MoveAbort {
                location: AbortLocation::Module(module_id),
                code,
                info,
            }
        } else {
            status
        }
    }

    fn finish_aborted_transaction(
        &self,
        prologue_session_change_set: SystemSessionChangeSet,
        gas_meter: &mut impl AptosGasMeter,
        txn_data: &TransactionMetadata,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        serialized_signers: &SerializedSigners,
        status: ExecutionStatus,
        log_context: &AdapterLogSchema,
        change_set_configs: &ChangeSetConfigs,
        traversal_context: &mut TraversalContext,
    ) -> Result<VMOutput, VMStatus> {
        // Storage refund is zero since no slots are deleted in aborted transactions.
        const ZERO_STORAGE_REFUND: u64 = 0;

        let should_create_account_resource =
            should_create_account_resource(txn_data, self.features(), resolver, module_storage)?;

        let (previous_session_change_set, fee_statement) = if should_create_account_resource {
            let mut abort_hook_session =
                AbortHookSession::new(self, txn_data, resolver, prologue_session_change_set);

            abort_hook_session.execute(|session| {
                create_account_if_does_not_exist(
                    session,
                    module_storage,
                    gas_meter,
                    txn_data.sender(),
                    traversal_context,
                )
                // If this fails, it is likely due to out of gas, so we try again without metering
                // and then validate below that we charged sufficiently.
                .or_else(|_err| {
                    create_account_if_does_not_exist(
                        session,
                        module_storage,
                        &mut UnmeteredGasMeter,
                        txn_data.sender(),
                        traversal_context,
                    )
                })
                .map_err(expect_no_verification_errors)
                .or_else(|err| {
                    expect_only_successful_execution(
                        err,
                        &format!("{:?}::{}", ACCOUNT_MODULE, CREATE_ACCOUNT_IF_DOES_NOT_EXIST),
                        log_context,
                    )
                })
            })?;

            let mut abort_hook_session_change_set =
                abort_hook_session.finish(change_set_configs, module_storage)?;
            if let Err(err) = self.charge_change_set(
                &mut abort_hook_session_change_set,
                gas_meter,
                txn_data,
                resolver,
                module_storage,
            ) {
                info!(
                    *log_context,
                    "Failed during charge_change_set: {:?}. Most likely exceeded gas limited.", err,
                );
            };

            let fee_statement =
                AptosVM::fee_statement_from_gas_meter(txn_data, gas_meter, ZERO_STORAGE_REFUND);

            // Verify we charged sufficiently for creating an account slot
            let gas_params = self.gas_params(log_context)?;
            let gas_unit_price = u64::from(txn_data.gas_unit_price());
            if gas_unit_price != 0 || !self.features().is_default_account_resource_enabled() {
                let gas_used = fee_statement.gas_used();
                let storage_fee = fee_statement.storage_fee_used();
                let storage_refund = fee_statement.storage_fee_refund();

                let actual = gas_used * gas_unit_price + storage_fee - storage_refund;
                let expected = u64::from(
                    gas_meter
                        .disk_space_pricing()
                        .hack_account_creation_fee_lower_bound(&gas_params.vm.txn),
                );
                if actual < expected {
                    expect_only_successful_execution(
                        PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                            .with_message(
                                "Insufficient fee for storing account for lazy account creation"
                                    .to_string(),
                            )
                            .finish(Location::Undefined),
                        &format!("{:?}::{}", ACCOUNT_MODULE, CREATE_ACCOUNT_IF_DOES_NOT_EXIST),
                        log_context,
                    )?;
                }
            }
            (abort_hook_session_change_set, fee_statement)
        } else {
            let fee_statement =
                AptosVM::fee_statement_from_gas_meter(txn_data, gas_meter, ZERO_STORAGE_REFUND);
            (prologue_session_change_set, fee_statement)
        };

        let mut epilogue_session = EpilogueSession::on_user_session_failure(
            self,
            txn_data,
            resolver,
            previous_session_change_set,
        );

        // Abort information is injected using the user defined error in the Move contract.
        let status = self.inject_abort_info_if_available(
            module_storage,
            traversal_context,
            log_context,
            status,
        );
        epilogue_session.execute(|session| {
            transaction_validation::run_failure_epilogue(
                session,
                module_storage,
                serialized_signers,
                gas_meter.balance(),
                fee_statement,
                self.features(),
                txn_data,
                log_context,
                traversal_context,
                self.is_simulation,
            )
        })?;
        epilogue_session.finish(fee_statement, status, change_set_configs, module_storage)
    }

    fn success_transaction_cleanup(
        &self,
        mut epilogue_session: EpilogueSession,
        module_storage: &impl AptosModuleStorage,
        serialized_signers: &SerializedSigners,
        gas_meter: &impl AptosGasMeter,
        txn_data: &TransactionMetadata,
        log_context: &AdapterLogSchema,
        change_set_configs: &ChangeSetConfigs,
        traversal_context: &mut TraversalContext,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        if self.gas_feature_version() >= 12 {
            // Check if the gas meter's internal counters are consistent.
            //
            // It's better to fail the transaction due to invariant violation than to allow
            // potentially bogus states to be committed.
            if let Err(err) = gas_meter.algebra().check_consistency() {
                println!(
                    "[aptos-vm][gas-meter][success-epilogue] {}",
                    err.message()
                        .unwrap_or("No message found -- this should not happen.")
                );
                return Err(err.finish(Location::Undefined).into());
            }
        }

        let fee_statement = AptosVM::fee_statement_from_gas_meter(
            txn_data,
            gas_meter,
            u64::from(epilogue_session.get_storage_fee_refund()),
        );
        epilogue_session.execute(|session| {
            transaction_validation::run_success_epilogue(
                session,
                module_storage,
                serialized_signers,
                gas_meter.balance(),
                fee_statement,
                self.features(),
                txn_data,
                log_context,
                traversal_context,
                self.is_simulation,
            )
        })?;
        let output = epilogue_session.finish(
            fee_statement,
            ExecutionStatus::Success,
            change_set_configs,
            module_storage,
        )?;

        Ok((VMStatus::Executed, output))
    }

    fn validate_and_execute_script(
        &self,
        session: &mut SessionExt<impl AptosMoveResolver>,
        serialized_signers: &SerializedSigners,
        code_storage: &impl AptosCodeStorage,
        // Note: cannot use AptosGasMeter because it is not implemented for
        //       UnmeteredGasMeter.
        gas_meter: &mut impl GasMeter,
        traversal_context: &mut TraversalContext,
        serialized_script: &Script,
        trace_recorder: &mut impl TraceRecorder,
    ) -> Result<(), VMStatus> {
        if !self
            .features()
            .is_enabled(FeatureFlag::ALLOW_SERIALIZED_SCRIPT_ARGS)
        {
            for arg in serialized_script.args() {
                if let TransactionArgument::Serialized(_) = arg {
                    return Err(PartialVMError::new(StatusCode::FEATURE_UNDER_GATING)
                        .finish(Location::Script)
                        .into_vm_status());
                }
            }
        }

        dispatch_loader!(code_storage, loader, {
            let legacy_loader_config = LegacyLoaderConfig {
                charge_for_dependencies: self.gas_feature_version() >= RELEASE_V1_10,
                charge_for_ty_tag_dependencies: self.gas_feature_version() >= RELEASE_V1_27,
            };
            let func = loader.load_script(
                &legacy_loader_config,
                gas_meter,
                traversal_context,
                serialized_script.code(),
                serialized_script.ty_args(),
            )?;

            // Check that unstable bytecode cannot be executed on mainnet and verify events.
            let script = func.owner_as_script()?;
            self.reject_unstable_bytecode_for_script(script)?;
            framework_call_validation::verify_no_restricted_functions_in_compiled_script(script)?;

            // Record the script's declared module dependencies as reads. These are a function of
            // the script bytecode, so recording them here keeps the read set independent of the
            // verified-script cache: its warmth depends on the execution schedule (parallel
            // interleaving, aborts), so deriving these reads from cache-gated dependency fetches
            // would make the hot-state promotion set nondeterministic across nodes.
            for (address, module_name) in script.immediate_dependencies_iter() {
                code_storage.record_module_read(address, module_name);
            }

            let args = dispatch_transaction_arg_validation!(
                session,
                &loader,
                gas_meter,
                traversal_context,
                serialized_signers,
                convert_txn_args(serialized_script.args()),
                &func,
                self.features().is_enabled(FeatureFlag::STRUCT_CONSTRUCTORS),
            )?;

            session.execute_loaded_function(
                func,
                args,
                gas_meter,
                traversal_context,
                &loader,
                trace_recorder,
            )?;
            Ok(())
        })
    }

    fn validate_and_execute_entry_function(
        &self,
        module_storage: &impl AptosModuleStorage,
        session: &mut SessionExt<impl AptosMoveResolver>,
        serialized_signers: &SerializedSigners,
        gas_meter: &mut impl AptosGasMeter,
        traversal_context: &mut TraversalContext,
        entry_fn: &EntryFunction,
        trace_recorder: &mut impl TraceRecorder,
    ) -> Result<(), VMStatus> {
        dispatch_loader!(module_storage, loader, {
            let legacy_loader_config = LegacyLoaderConfig {
                charge_for_dependencies: self.gas_feature_version() >= RELEASE_V1_10,
                charge_for_ty_tag_dependencies: self.gas_feature_version() >= RELEASE_V1_27,
            };
            let function = loader.load_instantiated_function(
                &legacy_loader_config,
                gas_meter,
                traversal_context,
                entry_fn.module(),
                entry_fn.function(),
                entry_fn.ty_args(),
            )?;

            // Native entry function is forbidden.
            if function.is_native() {
                return Err(
                    PartialVMError::new(StatusCode::USER_DEFINED_NATIVE_NOT_ALLOWED)
                        .with_message(
                            "Executing user defined native entry function is not allowed"
                                .to_string(),
                        )
                        .finish(Location::Module(entry_fn.module().clone()))
                        .into_vm_status(),
                );
            }

            // The check below should have been feature-gated in 1.11...
            if function.is_friend_or_private() {
                let maybe_randomness_annotation = get_randomness_annotation_for_entry_function(
                    entry_fn,
                    &function.owner_as_module()?.metadata,
                );
                if maybe_randomness_annotation.is_some() {
                    session.mark_unbiasable();
                }
            }

            let args = dispatch_transaction_arg_validation!(
                session,
                &loader,
                gas_meter,
                traversal_context,
                serialized_signers,
                entry_fn.args().to_vec(),
                &function,
                self.features().is_enabled(FeatureFlag::STRUCT_CONSTRUCTORS),
            )?;

            // Execute the function. The function also must be an entry function!
            function.is_entry_or_err()?;
            session.execute_loaded_function(
                function,
                args,
                gas_meter,
                traversal_context,
                &loader,
                trace_recorder,
            )?;
            Ok(())
        })
    }

    /// Charge intrinsic gas and any authentication/encryption surcharges for the transaction.
    /// Called at the start of each execution path (regular and multisig).
    fn charge_intrinsic_and_surcharges(
        gas_meter: &mut impl AptosGasMeter,
        txn_data: &TransactionMetadata,
    ) -> Result<(), VMStatus> {
        gas_meter.charge_intrinsic_gas_for_transaction(txn_data.transaction_size())?;
        if txn_data.is_keyless() {
            gas_meter.charge_keyless()?;
        }
        if txn_data.is_slh_dsa_sha2_128s() {
            gas_meter.charge_slh_dsa_sha2_128s()?;
        }
        if txn_data.is_encrypted_txn() {
            gas_meter.charge_encrypted_txn_decryption()?;
        }
        Ok(())
    }

    fn execute_script_or_entry_function<'a, 'r>(
        &self,
        resolver: &'r impl AptosMoveResolver,
        code_storage: &impl AptosCodeStorage,
        mut session: UserSession<'r>,
        serialized_signers: &SerializedSigners,
        gas_meter: &mut impl AptosGasMeter,
        traversal_context: &mut TraversalContext<'a>,
        txn_data: &TransactionMetadata,
        executable: TransactionExecutableRef<'a>, // TODO[Orderless]: Check what's the right lifetime to use here.
        log_context: &AdapterLogSchema,
        change_set_configs: &ChangeSetConfigs,
        trace_recorder: &mut impl TraceRecorder,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        fail_point!("aptos_vm::execute_script_or_entry_function", |_| {
            Err(VMStatus::Error {
                status_code: StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR,
                sub_status: Some(unknown_invariant_violation::EPARANOID_FAILURE),
                message: None,
            })
        });

        Self::charge_intrinsic_and_surcharges(gas_meter, txn_data)?;

        match executable {
            TransactionExecutableRef::Script(script) => {
                session.execute(|session| {
                    self.validate_and_execute_script(
                        session,
                        serialized_signers,
                        code_storage,
                        gas_meter,
                        traversal_context,
                        script,
                        trace_recorder,
                    )
                })?;
            },
            TransactionExecutableRef::EntryFunction(entry_fn) => {
                session.execute(|session| {
                    self.validate_and_execute_entry_function(
                        code_storage,
                        session,
                        serialized_signers,
                        gas_meter,
                        traversal_context,
                        entry_fn,
                        trace_recorder,
                    )
                })?;
            },
            TransactionExecutableRef::Encrypted => {
                // If the executable is still `Encrypted` here, it means that decryption
                // failed. Return an error so the caller runs the failure epilogue, which
                // increments the sequence number and charges gas.
                return Err(VMStatus::error(
                    StatusCode::FAILED_TO_DESERIALIZE_ARGUMENT,
                    Some(
                        "Encrypted transaction decryption failed; payload not available"
                            .to_string(),
                    ),
                ));
            },
            // Not reachable as this function should only be invoked for entry or script
            // transaction payload.
            _ => unreachable!("Only scripts or entry functions are executed"),
        };

        let user_session_change_set = self.resolve_pending_code_publish_and_finish_user_session(
            session,
            resolver,
            code_storage,
            gas_meter,
            traversal_context,
            change_set_configs,
        )?;

        let epilogue_session = self.charge_change_set_and_respawn_session(
            user_session_change_set,
            resolver,
            code_storage,
            gas_meter,
            txn_data,
        )?;

        // ============= Gas fee cannot change after this line =============

        self.success_transaction_cleanup(
            epilogue_session,
            code_storage,
            serialized_signers,
            gas_meter,
            txn_data,
            log_context,
            change_set_configs,
            traversal_context,
        )
    }

    fn charge_change_set(
        &self,
        change_set: &mut impl ChangeSetInterface,
        gas_meter: &mut impl AptosGasMeter,
        txn_data: &TransactionMetadata,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
    ) -> Result<GasQuantity<Octa>, VMStatus> {
        gas_meter.charge_io_gas_for_transaction(txn_data.transaction_size())?;
        for event in change_set.events_iter() {
            gas_meter.charge_io_gas_for_event(event)?;
        }
        for (key, op_size) in change_set.write_set_size_iter() {
            gas_meter.charge_io_gas_for_write(key, &op_size)?;
        }

        let mut storage_refund = gas_meter.process_storage_fee_for_all(
            change_set,
            txn_data.transaction_size,
            txn_data.gas_unit_price,
            resolver.as_executor_view(),
            module_storage,
        )?;
        if !self.features().is_storage_deletion_refund_enabled() {
            storage_refund = 0.into();
        }

        Ok(storage_refund)
    }

    fn charge_change_set_and_respawn_session<'r>(
        &self,
        mut user_session_change_set: UserSessionChangeSet,
        resolver: &'r impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        gas_meter: &mut impl AptosGasMeter,
        txn_data: &TransactionMetadata,
    ) -> Result<EpilogueSession<'r>, VMStatus> {
        let storage_refund = self.charge_change_set(
            &mut user_session_change_set,
            gas_meter,
            txn_data,
            resolver,
            module_storage,
        )?;

        Ok(EpilogueSession::on_user_session_success(
            self,
            txn_data,
            resolver,
            user_session_change_set,
            storage_refund,
        ))
    }

    // Execute a multisig transaction:
    // 1. Obtain the payload of the transaction to execute. This could have been stored on chain
    // when the multisig transaction was created.
    // 2. Execute the target payload. If this fails, discard the session and keep the gas meter and
    // failure object. In case of success, keep the session and also do any necessary module publish
    // cleanup.
    // 3. Call post transaction cleanup function in multisig account module with the result from (2)
    fn execute_multisig_transaction<'r>(
        &self,
        resolver: &'r impl AptosMoveResolver,
        code_storage: &impl AptosCodeStorage,
        mut session: UserSession<'r>,
        serialized_signers: &SerializedSigners,
        prologue_session_change_set: &SystemSessionChangeSet,
        gas_meter: &mut impl AptosGasMeter,
        traversal_context: &mut TraversalContext,
        txn_data: &TransactionMetadata,
        executable: TransactionExecutableRef,
        multisig_address: AccountAddress,
        log_context: &AdapterLogSchema,
        change_set_configs: &ChangeSetConfigs,
        trace_recorder: &mut impl TraceRecorder,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        fail_point!("move_adapter::execute_multisig_transaction", |_| {
            Err(VMStatus::error(
                StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR,
                None,
            ))
        });

        Self::charge_intrinsic_and_surcharges(gas_meter, txn_data)?;

        // Step 1: Obtain the payload. If any errors happen here, the entire transaction should fail
        let invariant_violation_error = || {
            PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                .with_message("MultiSig transaction error".to_string())
                .finish(Location::Undefined)
        };
        let provided_payload = match executable {
            TransactionExecutableRef::EntryFunction(entry_func) => {
                // TODO[Orderless]: For backward compatibility reasons, still using `MultisigTransactionPayload` here.
                // Find a way to deprecate this.
                bcs::to_bytes(&MultisigTransactionPayload::EntryFunction(
                    entry_func.clone(),
                ))
                .map_err(|_| invariant_violation_error())?
            },
            TransactionExecutableRef::Empty => {
                // Default to empty bytes if payload is not provided.
                if self
                    .features()
                    .is_abort_if_multisig_payload_mismatch_enabled()
                {
                    vec![]
                } else {
                    bcs::to_bytes::<Vec<u8>>(&vec![]).map_err(|_| invariant_violation_error())?
                }
            },
            TransactionExecutableRef::Script(script) => {
                if !self.features().is_multisig_script_enabled() {
                    let s = VMStatus::error(
                        StatusCode::FEATURE_UNDER_GATING,
                        Some("Multisig script payload is not enabled".to_string()),
                    );
                    return Ok((s, discarded_output(StatusCode::FEATURE_UNDER_GATING)));
                }
                bcs::to_bytes(&MultisigTransactionPayload::Script(script.clone()))
                    .map_err(|_| invariant_violation_error())?
            },
            TransactionExecutableRef::Encrypted => {
                // Decryption failed. Return an error so the caller runs the failure epilogue,
                // which increments the sequence number and charges gas.
                return Err(VMStatus::error(
                    StatusCode::FAILED_TO_DESERIALIZE_ARGUMENT,
                    Some(
                        "Encrypted multisig transaction decryption failed; payload not available"
                            .to_string(),
                    ),
                ));
            },
        };
        // Failures here will be propagated back.
        let payload_bytes: Vec<Vec<u8>> = session
            .execute(|session| {
                session.execute_function_bypass_visibility(
                    &MULTISIG_ACCOUNT_MODULE,
                    GET_NEXT_TRANSACTION_PAYLOAD,
                    vec![],
                    serialize_values(&vec![
                        MoveValue::Address(multisig_address),
                        MoveValue::vector_u8(provided_payload),
                    ]),
                    gas_meter,
                    traversal_context,
                    code_storage,
                )
            })?
            .return_values
            .into_iter()
            .map(|(bytes, _ty)| bytes)
            .collect::<Vec<_>>();
        let payload_bytes = payload_bytes
            .first()
            // We expect the payload to either exists on chain or be passed along with the
            // transaction.
            .ok_or_else(|| {
                PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                    .with_message("Multisig payload bytes return error".to_string())
                    .finish(Location::Undefined)
            })?;
        // We have to deserialize twice as the first time returns the actual return type of the
        // function, which is vec<u8>. The second time deserializes it into the correct
        // EntryFunction payload type.
        // If either deserialization fails for some reason, that means the user provided incorrect
        // payload data either during transaction creation or execution.
        let deserialization_error = || {
            PartialVMError::new(StatusCode::FAILED_TO_DESERIALIZE_ARGUMENT)
                .finish(Location::Undefined)
        };
        let payload_bytes =
            bcs::from_bytes::<Vec<u8>>(payload_bytes).map_err(|_| deserialization_error())?;
        let payload = bcs::from_bytes::<MultisigTransactionPayload>(&payload_bytes)
            .map_err(|_| deserialization_error())?;

        // Step 2: Execute the target payload. Transaction failure here is tolerated. In case of any
        // failures, we'll discard the session and start a new one. This ensures that any data
        // changes are not persisted.
        // The multisig transaction would still be considered executed even if execution fails.
        let execution_result = self.execute_multisig_payload(
            resolver,
            code_storage,
            session,
            gas_meter,
            traversal_context,
            multisig_address,
            &payload,
            change_set_configs,
            trace_recorder,
        );

        // Step 3: Call post transaction cleanup function in multisig account module with the result
        // from Step 2.
        // Note that we don't charge execution or writeset gas for cleanup routines. This is
        // consistent with the high-level success/failure cleanup routines for user transactions.
        let cleanup_args = serialize_values(&vec![
            MoveValue::Address(txn_data.sender),
            MoveValue::Address(multisig_address),
            MoveValue::vector_u8(payload_bytes),
        ]);

        let epilogue_session = match execution_result {
            Err(execution_error) => self.failure_multisig_payload_cleanup(
                resolver,
                code_storage,
                prologue_session_change_set,
                execution_error,
                txn_data,
                cleanup_args,
                traversal_context,
            )?,
            Ok(user_session_change_set) => {
                // Charge gas for write set before we do cleanup. This ensures we don't charge gas for
                // cleanup write set changes, which is consistent with outer-level success cleanup
                // flow. We also wouldn't need to worry that we run out of gas when doing cleanup.
                let mut epilogue_session = self.charge_change_set_and_respawn_session(
                    user_session_change_set,
                    resolver,
                    code_storage,
                    gas_meter,
                    txn_data,
                )?;
                epilogue_session.execute(|session| {
                    session
                        .execute_function_bypass_visibility(
                            &MULTISIG_ACCOUNT_MODULE,
                            SUCCESSFUL_TRANSACTION_EXECUTION_CLEANUP,
                            vec![],
                            cleanup_args,
                            &mut UnmeteredGasMeter,
                            traversal_context,
                            code_storage,
                        )
                        .map_err(|e| e.into_vm_status())
                })?;
                epilogue_session
            },
        };

        // TODO(Gas): Charge for aggregator writes
        self.success_transaction_cleanup(
            epilogue_session,
            code_storage,
            serialized_signers,
            gas_meter,
            txn_data,
            log_context,
            change_set_configs,
            traversal_context,
        )
    }

    fn execute_multisig_payload(
        &self,
        resolver: &impl AptosMoveResolver,
        code_storage: &impl AptosCodeStorage,
        mut session: UserSession,
        gas_meter: &mut impl AptosGasMeter,
        traversal_context: &mut TraversalContext,
        multisig_address: AccountAddress,
        payload: &MultisigTransactionPayload,
        change_set_configs: &ChangeSetConfigs,
        trace_recorder: &mut impl TraceRecorder,
    ) -> Result<UserSessionChangeSet, VMStatus> {
        let serialized_signers =
            SerializedSigners::new(vec![serialized_signer(&multisig_address)], None);

        // If txn args are not valid, we'd still consider the transaction as executed but
        // failed. This is primarily because it's unrecoverable at this point.
        session.execute(|session| match payload {
            MultisigTransactionPayload::EntryFunction(entry_function) => self
                .validate_and_execute_entry_function(
                    code_storage,
                    session,
                    &serialized_signers,
                    gas_meter,
                    traversal_context,
                    entry_function,
                    trace_recorder,
                ),
            MultisigTransactionPayload::Script(script) => self.validate_and_execute_script(
                session,
                &serialized_signers,
                code_storage,
                gas_meter,
                traversal_context,
                script,
                trace_recorder,
            ),
        })?;

        // Resolve any pending module publishes in case the multisig transaction is deploying
        // modules.
        self.resolve_pending_code_publish_and_finish_user_session(
            session,
            resolver,
            code_storage,
            gas_meter,
            traversal_context,
            change_set_configs,
        )
    }

    fn failure_multisig_payload_cleanup<'r>(
        &self,
        resolver: &'r impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        prologue_session_change_set: &SystemSessionChangeSet,
        execution_error: VMStatus,
        txn_data: &TransactionMetadata,
        mut cleanup_args: Vec<Vec<u8>>,
        traversal_context: &mut TraversalContext,
    ) -> Result<EpilogueSession<'r>, VMStatus> {
        // Start a fresh session for running cleanup that does not contain any changes from
        // the inner function call earlier (since it failed).
        let mut epilogue_session = EpilogueSession::on_user_session_failure(
            self,
            txn_data,
            resolver,
            prologue_session_change_set.clone(),
        );
        let execution_error = ExecutionError::try_from(execution_error)
            .map_err(|_| VMStatus::error(StatusCode::UNREACHABLE, None))?;
        // Serialization is not expected to fail so we're using invariant_violation error here.
        cleanup_args.push(bcs::to_bytes(&execution_error).map_err(|_| {
            PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                .with_message("MultiSig payload cleanup error.".to_string())
                .finish(Location::Undefined)
        })?);
        epilogue_session.execute(|session| {
            session
                .execute_function_bypass_visibility(
                    &MULTISIG_ACCOUNT_MODULE,
                    FAILED_TRANSACTION_EXECUTION_CLEANUP,
                    vec![],
                    cleanup_args,
                    &mut UnmeteredGasMeter,
                    traversal_context,
                    module_storage,
                )
                .map_err(|e| e.into_vm_status())
        })?;
        Ok(epilogue_session)
    }

    /// Deserialize a module bundle.
    fn deserialize_module_bundle(&self, modules: &ModuleBundle) -> VMResult<Vec<CompiledModule>> {
        let mut result = vec![];
        for module_blob in modules.iter() {
            match CompiledModule::deserialize_with_config(
                module_blob.code(),
                self.deserializer_config(),
            ) {
                Ok(module) => {
                    result.push(module);
                },
                Err(_err) => {
                    return Err(PartialVMError::new(StatusCode::CODE_DESERIALIZATION_ERROR)
                        .finish(Location::Undefined))
                },
            }
        }
        Ok(result)
    }

    /// Resolve a pending code publish request registered via the NativeCodeContext.
    fn resolve_pending_code_publish_and_finish_user_session(
        &self,
        mut session: UserSession,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        gas_meter: &mut impl AptosGasMeter,
        traversal_context: &mut TraversalContext,
        change_set_configs: &ChangeSetConfigs,
    ) -> Result<UserSessionChangeSet, VMStatus> {
        let maybe_publish_request = session.execute(|session| session.extract_publish_request());
        if maybe_publish_request.is_none() {
            let change_set = session.finish(change_set_configs, module_storage)?;
            return UserSessionChangeSet::new(
                change_set,
                ModuleWriteSet::empty(),
                change_set_configs,
            );
        }

        let PublishRequest {
            destination,
            bundle,
            expected_modules,
            allowed_deps,
            check_compat: _,
        } = maybe_publish_request.expect("Publish request exists");

        let modules = self.deserialize_module_bundle(&bundle)?;
        let modules: &Vec<CompiledModule> =
            traversal_context.referenced_module_bundles.alloc(modules);

        // Whether loading modules lazily, or as a full transitive closure, we always need to meter
        // 1) old versions of modules because they are used for compatibility checks, and 2) new
        // modules.
        if self.gas_feature_version() >= RELEASE_V1_10 {
            // Charge old versions of existing modules, in case of upgrades.
            for module in modules.iter() {
                let addr = module.self_addr();
                let name = module.self_name();

                if !traversal_context.visit_if_not_special_address(addr, name) {
                    continue;
                }

                let size_if_old_module_exists = module_storage
                    .unmetered_get_module_size(addr, name)?
                    .map(|v| v as u64);
                if let Some(old_size) = size_if_old_module_exists {
                    gas_meter
                        .charge_dependency(
                            DependencyKind::Existing,
                            addr,
                            name,
                            NumBytes::new(old_size),
                        )
                        .map_err(|err| {
                            err.finish(Location::Module(ModuleId::new(*addr, name.to_owned())))
                        })?;
                }
            }

            // Charge all modules in the bundle that is about to be published.
            for (module, blob) in modules.iter().zip(bundle.iter()) {
                let addr = module.self_addr();
                let name = module.self_name();
                gas_meter
                    .charge_dependency(
                        DependencyKind::New,
                        addr,
                        name,
                        NumBytes::new(blob.code().len() as u64),
                    )
                    .map_err(|err| err.finish(Location::Undefined))?;

                // In case of lazy loading: add all modules in a bundle as visited to avoid double
                // charging during module initialization.
                if self.features().is_lazy_loading_enabled() {
                    traversal_context.visit_if_not_special_address(addr, name);
                }
            }

            // Charge all immediate dependencies of a published package.
            self.charge_package_dependencies(
                module_storage,
                gas_meter,
                traversal_context,
                modules,
            )?;
        }

        for (module, blob) in modules.iter().zip(bundle.iter()) {
            // TODO(Gas): Make budget configurable.
            let budget = 2048 + blob.code().len() as u64 * 20;
            move_binary_format::check_complexity::check_module_complexity(module, budget)
                .map_err(|err| err.finish(Location::Undefined))?;
        }

        self.validate_publish_request(
            module_storage,
            traversal_context,
            gas_meter,
            modules,
            expected_modules,
            allowed_deps,
        )?;

        let check_struct_layout = true;
        let check_friend_linking = !self
            .features()
            .is_enabled(FeatureFlag::TREAT_FRIEND_AS_PRIVATE);
        // TODO(#17171): remove this once 1.34 is in production.
        let function_compat_bug = self.gas_feature_version() < gas_feature_versions::RELEASE_V1_34;
        // Allow downgrading the visibility of an `entry` function from
        // `friend/package` to private during an upgrade.
        let allow_friend_entry_visibility_downgrade = self
            .features()
            .is_enabled(FeatureFlag::ALLOW_FRIEND_ENTRY_VISIBILITY_DOWNGRADE);
        let compatibility_checks = Compatibility::new(
            check_struct_layout,
            check_friend_linking,
            self.timed_features()
                .is_enabled(TimedFeatureFlag::EntryCompatibility),
            function_compat_bug,
            allow_friend_entry_visibility_downgrade,
        );

        session.finish_with_module_publishing_and_initialization(
            resolver,
            module_storage,
            gas_meter,
            traversal_context,
            self.features(),
            self.gas_feature_version(),
            change_set_configs,
            destination,
            bundle,
            modules,
            compatibility_checks,
        )
    }

    fn charge_package_dependencies<'a>(
        &self,
        module_storage: &impl AptosModuleStorage,
        gas_meter: &mut impl AptosGasMeter,
        traversal_context: &mut TraversalContext<'a>,
        modules: &'a [CompiledModule],
    ) -> Result<(), VMStatus> {
        // Compute all IDs used in the bundle. Later, exclude these from the set of immediate
        // dependencies and friends of the bundle for charging / checks.
        let module_ids_in_bundle = modules
            .iter()
            .map(|module| (module.self_addr(), module.self_name()))
            .collect::<BTreeSet<_>>();

        // Not lazy loading: traverse all transitive dependencies and charge gas. This will
        // recursively traverse all dependencies of the immediate dependencies and friends of the
        // published bundle.
        if !self.features().is_lazy_loading_enabled() {
            check_dependencies_and_charge_gas(
                module_storage,
                gas_meter,
                traversal_context,
                modules
                    .iter()
                    .flat_map(|module| {
                        module
                            .immediate_dependencies_iter()
                            .chain(module.immediate_friends_iter())
                    })
                    .filter(|addr_and_name| !module_ids_in_bundle.contains(addr_and_name)),
            )?;
            return Ok(());
        }

        // Lazy loading otherwise.

        // With lazy loading, we will check only immediate dependencies for linking checks,
        // not the whole dependencies closure, so charge gas here for them.
        for (dep_addr, dep_name) in modules
            .iter()
            .flat_map(|module| module.immediate_dependencies_iter())
            .filter(|addr_and_name| !module_ids_in_bundle.contains(addr_and_name))
        {
            if traversal_context.visit_if_not_special_address(dep_addr, dep_name) {
                let size = module_storage
                    .unmetered_get_existing_module_size(dep_addr, dep_name)
                    .map(|v| v as u64)?;
                gas_meter
                    .charge_dependency(
                        DependencyKind::Existing,
                        dep_addr,
                        dep_name,
                        NumBytes::new(size),
                    )
                    .map_err(|err| err.finish(Location::Undefined))?;
            }
        }

        // Also, we need to make sure friends, when published, are limited to the same
        // package (bundle).
        for (friend_addr, friend_name) in modules
            .iter()
            .flat_map(|module| module.immediate_friends_iter())
        {
            if !module_ids_in_bundle.contains(&(friend_addr, friend_name)) {
                let msg = format!(
                    "Module {}::{} is declared as a friend and should be part of the \
                             module bundle, but it is not",
                    friend_addr, friend_name
                );
                let err = PartialVMError::new(StatusCode::FRIEND_NOT_FOUND_IN_MODULE_BUNDLE)
                    .with_message(msg)
                    .finish(Location::Undefined)
                    .into_vm_status();
                return Err(err);
            }
        }
        Ok(())
    }

    /// Validate a publish request.
    fn validate_publish_request(
        &self,
        module_storage: &impl AptosModuleStorage,
        traversal_context: &mut TraversalContext,
        gas_meter: &mut impl AptosGasMeter,
        modules: &[CompiledModule],
        mut expected_modules: BTreeSet<String>,
        allowed_deps: Option<BTreeMap<AccountAddress, BTreeSet<String>>>,
    ) -> VMResult<()> {
        self.reject_unstable_bytecode(modules)?;
        self.reject_legacy_module_bytecode(gas_meter, modules)?;
        native_validation::validate_module_natives(modules)?;

        for m in modules {
            if !expected_modules.remove(m.self_id().name().as_str()) {
                return Err(Self::metadata_validation_error(&format!(
                    "unregistered module: '{}'",
                    m.self_id().name()
                )));
            }
            if let Some(allowed) = &allowed_deps {
                for dep in m.immediate_dependencies() {
                    if !allowed
                        .get(dep.address())
                        .map(|modules| {
                            modules.contains("") || modules.contains(dep.name().as_str())
                        })
                        .unwrap_or(false)
                    {
                        return Err(Self::metadata_validation_error(&format!(
                            "unregistered dependency: '{}'",
                            dep
                        )));
                    }
                }
            }
            verify_module_metadata_for_module_publishing(m, self.features())
                .map_err(|err| Self::metadata_validation_error(&err.to_string()))?;
        }

        resource_groups::validate_resource_groups(
            self.features(),
            module_storage,
            traversal_context,
            gas_meter,
            modules,
        )?;
        framework_call_validation::validate_module_events(
            self.features(),
            module_storage,
            traversal_context,
            modules,
        )?;

        if !expected_modules.is_empty() {
            return Err(Self::metadata_validation_error(
                "not all registered modules published",
            ));
        }
        Ok(())
    }

    /// Reject publishing of legacy module bytecode. Publishing only; modules already on chain
    /// keep loading and executing at any version.
    ///
    /// Two gates apply, and the stricter one wins:
    ///   - `TimedFeatureFlag::RejectV5ModulePublishing` bans v5.
    ///   - From gas feature version 1.50, the on-chain `txn.min_module_bytecode_version` gas
    ///     parameter sets the minimum publishable version.
    fn reject_legacy_module_bytecode(
        &self,
        gas_meter: &impl AptosGasMeter,
        modules: &[CompiledModule],
    ) -> VMResult<()> {
        // Nothing below `VERSION_MIN` deserializes, so start from there.
        let mut min_version = u64::from(VERSION_MIN);
        if self
            .timed_features()
            .is_enabled(TimedFeatureFlag::RejectV5ModulePublishing)
        {
            min_version = min_version.max(u64::from(VERSION_5 + 1));
        }
        if self.gas_feature_version() >= RELEASE_V1_50 {
            min_version = min_version.max(u64::from(
                gas_meter.vm_gas_params().txn.min_module_bytecode_version,
            ));
        }

        for module in modules {
            if u64::from(module.version) < min_version {
                return Err(PartialVMError::new(StatusCode::CONSTRAINT_NOT_SATISFIED)
                    .with_message(format!(
                        "publishing module bytecode version {} is not allowed; the minimum \
                         publishable version is {}",
                        module.version, min_version
                    ))
                    .finish(Location::Undefined));
            }
        }
        Ok(())
    }

    /// Check whether the bytecode can be published to mainnet based on the unstable tag in the metadata
    fn reject_unstable_bytecode(&self, modules: &[CompiledModule]) -> VMResult<()> {
        if self.chain_id().is_mainnet() {
            for module in modules {
                if let Some(metadata) = get_compilation_metadata(module) {
                    if metadata.unstable {
                        return Err(PartialVMError::new(StatusCode::UNSTABLE_BYTECODE_REJECTED)
                            .with_message(
                                "code marked unstable is not published on mainnet".to_string(),
                            )
                            .finish(Location::Undefined));
                    }
                }
            }
        }
        Ok(())
    }

    /// Check whether the script can be run on mainnet based on the unstable tag in the metadata
    pub fn reject_unstable_bytecode_for_script(&self, script: &CompiledScript) -> VMResult<()> {
        if self.chain_id().is_mainnet() {
            if let Some(metadata) = get_compilation_metadata(script) {
                if metadata.unstable {
                    return Err(PartialVMError::new(StatusCode::UNSTABLE_BYTECODE_REJECTED)
                        .with_message("script marked unstable cannot be run on mainnet".to_string())
                        .finish(Location::Script));
                }
            }
        }
        Ok(())
    }

    fn metadata_validation_error(msg: &str) -> VMError {
        PartialVMError::new(StatusCode::CONSTRAINT_NOT_SATISFIED)
            .with_message(format!("metadata and code bundle mismatch: {}", msg))
            .finish(Location::Undefined)
    }

    fn validate_signed_transaction(
        &self,
        session: &mut SessionExt<impl AptosMoveResolver>,
        module_storage: &impl ModuleStorage,
        transaction: &SignedTransaction,
        transaction_data: &TransactionMetadata,
        log_context: &AdapterLogSchema,
        traversal_context: &mut TraversalContext,
        gas_meter: &mut impl AptosGasMeter,
    ) -> Result<SerializedSigners, VMStatus> {
        // Check transaction format.
        if transaction.contains_duplicate_signers() {
            return Err(VMStatus::error(
                StatusCode::SIGNERS_CONTAIN_DUPLICATES,
                None,
            ));
        }

        let keyless_authenticators = aptos_types::keyless::get_authenticators(transaction)
            .map_err(|_| VMStatus::error(StatusCode::INVALID_SIGNATURE, None))?;

        // If there are keyless TXN authenticators, validate them all.
        if !keyless_authenticators.is_empty() && !self.is_simulation {
            aptos_keyless_validation::validate_authenticators(
                self.environment().keyless_pvk(),
                self.environment().keyless_configuration(),
                &keyless_authenticators,
                self.features(),
                &keyless_validation::ResolverStateView {
                    resolver: session.resolver,
                    module_storage,
                },
            )?;
        }

        // Account Abstraction dispatchable authentication.
        let senders = transaction_data.senders();
        let proofs = transaction_data.authentication_proofs();

        // Validate that the number of senders matches the number of authentication proofs
        if senders.len() != proofs.len() {
            return Err(VMStatus::error(
                StatusCode::INVALID_NUMBER_OF_AUTHENTICATION_PROOFS,
                Some(format!(
                    "Mismatch between senders count ({}) and authentication proofs count ({})",
                    senders.len(),
                    proofs.len()
                )),
            ));
        }

        // Add fee payer.
        let fee_payer_signer = if let Some(fee_payer) = transaction_data.fee_payer {
            Some(match &transaction_data.fee_payer_authentication_proof {
                Some(AuthenticationProof::Abstract {
                    function_info,
                    auth_data,
                }) => {
                    let enabled = match auth_data {
                        AbstractAuthenticationData::V1 { .. } => {
                            self.features().is_account_abstraction_enabled()
                        },
                        AbstractAuthenticationData::DerivableV1 { .. } => {
                            self.features().is_derivable_account_abstraction_enabled()
                        },
                    };
                    if enabled {
                        dispatchable_authenticate(
                            session,
                            gas_meter,
                            fee_payer,
                            function_info.clone(),
                            auth_data,
                            traversal_context,
                            module_storage,
                        )
                        .map_err(|mut vm_error| {
                            if vm_error.major_status() == OUT_OF_GAS {
                                vm_error
                                    .set_major_status(ACCOUNT_AUTHENTICATION_GAS_LIMIT_EXCEEDED);
                            }
                            vm_error.into_vm_status()
                        })
                    } else {
                        return Err(VMStatus::error(StatusCode::FEATURE_UNDER_GATING, None));
                    }
                },
                _ => Ok(serialized_signer(&fee_payer)),
            }?)
        } else {
            None
        };
        let sender_signers = itertools::zip_eq(senders, proofs)
            .map(|(sender, proof)| match proof {
                AuthenticationProof::Abstract {
                    function_info,
                    auth_data,
                } => {
                    let enabled = match auth_data {
                        AbstractAuthenticationData::V1 { .. } => {
                            self.features().is_account_abstraction_enabled()
                        },
                        AbstractAuthenticationData::DerivableV1 { .. } => {
                            self.features().is_derivable_account_abstraction_enabled()
                        },
                    };
                    if enabled {
                        dispatchable_authenticate(
                            session,
                            gas_meter,
                            sender,
                            function_info.clone(),
                            auth_data,
                            traversal_context,
                            module_storage,
                        )
                        .map_err(|mut vm_error| {
                            if vm_error.major_status() == OUT_OF_GAS {
                                vm_error
                                    .set_major_status(ACCOUNT_AUTHENTICATION_GAS_LIMIT_EXCEEDED);
                            }
                            vm_error.into_vm_status()
                        })
                    } else {
                        Err(VMStatus::error(StatusCode::FEATURE_UNDER_GATING, None))
                    }
                },
                _ => Ok(serialized_signer(&sender)),
            })
            .collect::<Result<_, _>>()?;

        let serialized_signers = SerializedSigners::new(sender_signers, fee_payer_signer);

        if matches!(transaction.payload(), TransactionPayload::Payload(_))
            && !self.features().is_transaction_payload_v2_enabled()
        {
            return Err(VMStatus::error(
                StatusCode::FEATURE_UNDER_GATING,
                Some(
                    "User transactions with TransactionPayloadInner variant are not yet supported"
                        .to_string(),
                ),
            ));
        }

        if !self.features().is_orderless_txns_enabled() {
            if let ReplayProtector::Nonce(_) = transaction.replay_protector() {
                return Err(VMStatus::error(
                    StatusCode::FEATURE_UNDER_GATING,
                    Some("Orderless transactions are not yet supported".to_string()),
                ));
            }
        }

        if transaction.payload().is_encrypted_variant()
            && !self.features().is_encrypted_transactions_enabled()
        {
            return Err(VMStatus::error(
                StatusCode::FEATURE_UNDER_GATING,
                Some("Encrypted transactions are not yet supported".to_string()),
            ));
        }

        // The prologue MUST be run AFTER any validation. Otherwise you may run prologue and hit
        // SEQUENCE_NUMBER_TOO_NEW if there is more than one transaction from the same sender and
        // end up skipping validation.
        let executable = transaction
            .executable_ref()
            .map_err(|_| deprecated_module_bundle!())?;
        let extra_config = transaction.extra_config();
        self.run_prologue_with_payload(
            session,
            module_storage,
            &serialized_signers,
            executable,
            extra_config,
            transaction_data,
            log_context,
            traversal_context,
        )?;
        Ok(serialized_signers)
    }

    // Called when the execution of the user transaction fails, in order to discard the
    // transaction, or clean up the failed state.
    fn on_user_transaction_execution_failure(
        &self,
        prologue_session_change_set: SystemSessionChangeSet,
        err: VMStatus,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        serialized_signers: &SerializedSigners,
        txn_data: &TransactionMetadata,
        log_context: &AdapterLogSchema,
        gas_meter: &mut impl AptosGasMeter,
        change_set_configs: &ChangeSetConfigs,
        traversal_context: &mut TraversalContext,
    ) -> (VMStatus, VMOutput) {
        self.failed_transaction_cleanup(
            prologue_session_change_set,
            err,
            gas_meter,
            txn_data,
            resolver,
            module_storage,
            serialized_signers,
            log_context,
            change_set_configs,
            traversal_context,
        )
    }

    fn execute_user_transaction_impl(
        &self,
        resolver: &impl AptosMoveResolver,
        code_storage: &impl AptosCodeStorage,
        txn: &SignedTransaction,
        txn_data: TransactionMetadata,
        log_context: &AdapterLogSchema,
        gas_meter: &mut impl AptosGasMeter,
        mut trace_recorder: impl TraceRecorder,
    ) -> (VMStatus, VMOutput) {
        let _timer = VM_TIMER.timer_with_label("AptosVM::execute_user_transaction_impl");

        let traversal_storage = TraversalStorage::new();
        let mut traversal_context = TraversalContext::new(&traversal_storage);

        // Revalidate the transaction.
        let mut prologue_session = PrologueSession::new(self, &txn_data, resolver);
        let initial_gas = gas_meter.balance();
        let serialized_signers = unwrap_or_discard!(prologue_session.execute(|session| {
            self.validate_signed_transaction(
                session,
                code_storage,
                txn,
                &txn_data,
                log_context,
                &mut traversal_context,
                gas_meter,
            )
        }));

        if self.features().is_account_abstraction_enabled()
            || self.features().is_derivable_account_abstraction_enabled()
        {
            let max_aa_gas = unwrap_or_discard!(self.gas_params(log_context))
                .vm
                .txn
                .max_aa_gas;
            if max_aa_gas < txn_data.max_gas_amount() {
                // Reset initial gas after validation with max_aa_gas.
                unwrap_or_discard!(gas_meter
                    .inject_balance(txn_data.max_gas_amount().checked_sub(max_aa_gas).unwrap()));
            }
        } else {
            assert_eq!(initial_gas, gas_meter.balance());
        }

        let storage_gas_params = unwrap_or_discard!(self.storage_gas_params(log_context));
        let change_set_configs = &storage_gas_params.change_set_configs;
        let (prologue_change_set, mut user_session) = unwrap_or_discard!(prologue_session
            .into_user_session(self, &txn_data, resolver, change_set_configs, code_storage,));

        let should_create_account_resource_timer =
            VM_TIMER.timer_with_label("AptosVM::create_account_resource_lazily");
        let should_create_account_resource = unwrap_or_discard!(should_create_account_resource(
            &txn_data,
            self.features(),
            resolver,
            code_storage
        ));
        if should_create_account_resource {
            unwrap_or_discard!(
                user_session.execute(|session| create_account_if_does_not_exist(
                    session,
                    code_storage,
                    gas_meter,
                    txn.sender(),
                    &mut traversal_context,
                ))
            );
        }
        drop(should_create_account_resource_timer);

        let payload_timer =
            VM_TIMER.timer_with_label("AptosVM::execute_user_transaction_impl [payload]");

        // `validate_signed_transaction` function already discards the transactions with `TransactionPayloadInner` type payload if the
        // corresponding feature flag (`TransactionPayloadV2`) is disabled. Therefore, we don't need to check the feature flag here again.
        let executable = match txn.executable_ref() {
            Ok(executable) => executable,
            Err(_) => return unwrap_or_discard!(Err(deprecated_module_bundle!())),
        };

        // Retryable decryption failures (BatchLimitReached / ExecuteBlockLimitReached
        // / EpochEndRetry) are kept out of the executed block by the consensus
        // decryption pipeline (see `DecryptionResult::retry_txns`): they stay
        // uncommitted and are re-proposed via the quorum store. They must never
        // reach execution — emitting a `TransactionStatus::Retry` output here would
        // be committed/materialized by Block-STM and violate its materialization
        // invariant (`check_materialization`). Non-retryable failures (e.g.
        // CryptoFailure, TrustedSetupExhausted) still execute and discard as usual.
        debug_assert!(
            !txn.payload()
                .decryption_failure_reason()
                .is_some_and(|reason| reason.is_retryable()),
            "retryable decryption failure reached the VM; consensus must exclude it \
             from the executed set"
        );

        let multisig_address = txn.multisig_address();
        let result = if let Some(multisig_address) = multisig_address {
            self.execute_multisig_transaction(
                resolver,
                code_storage,
                user_session,
                &serialized_signers,
                &prologue_change_set,
                gas_meter,
                &mut traversal_context,
                &txn_data,
                executable,
                multisig_address,
                log_context,
                change_set_configs,
                &mut trace_recorder,
            )
        } else {
            self.execute_script_or_entry_function(
                resolver,
                code_storage,
                user_session,
                &serialized_signers,
                gas_meter,
                &mut traversal_context,
                &txn_data,
                executable,
                log_context,
                change_set_configs,
                &mut trace_recorder,
            )
        };
        drop(payload_timer);

        let gas_usage = txn_data
            .max_gas_amount()
            .checked_sub(gas_meter.balance())
            .expect("Balance should always be less than or equal to max gas amount set");
        TXN_GAS_USAGE.observe(u64::from(gas_usage) as f64);

        let (vm_status, mut output) = result.unwrap_or_else(|err| {
            self.on_user_transaction_execution_failure(
                prologue_change_set,
                err,
                resolver,
                code_storage,
                &serialized_signers,
                &txn_data,
                log_context,
                gas_meter,
                change_set_configs,
                &mut traversal_context,
            )
        });
        if txn.is_encrypted_txn() {
            // Log the VM execution result for encrypted transactions.
            info!(
                "Encrypted user transaction executed. txn_hash={}, sender={}, status={:?}, gas_used={}, output_status={:?}, vm_status={:?}",
                txn.committed_hash(),
                txn.sender(),
                vm_status,
                gas_usage,
                output.status(),
                vm_status,
            );
        }

        // Only if user transaction succeeded, record the trace of all executed instructions.
        // If transaction did not succeed, its side effects are discarded and so there is no
        // need to replay the trace for extra runtime checks.
        if output
            .status()
            .as_kept_status()
            .is_ok_and(|s| s.is_success())
        {
            output.set_trace(trace_recorder.finish());
        }

        (vm_status, output)
    }

    /// Main entrypoint for executing a user transaction that also allows the customization of the
    /// gas meter to be used.
    pub fn execute_user_transaction_with_custom_gas_meter<'a, C, G, F>(
        &self,
        resolver: &'a impl AptosMoveResolver,
        code_storage: &'a C,
        txn: &SignedTransaction,
        log_context: &AdapterLogSchema,
        make_gas_meter: F,
        auxiliary_info: &AuxiliaryInfo,
    ) -> Result<(VMStatus, VMOutput, G), VMStatus>
    where
        C: AptosCodeStorage + BlockSynchronizationKillSwitch,
        G: AptosGasMeter,
        F: FnOnce(
            u64,
            VMGasParameters,
            StorageGasParameters,
            Option<&TxnLimitsRequest>,
            Gas,
            &'a C,
        ) -> G,
    {
        self.check_authenticator_features(txn.authenticator_ref())?;
        let txn_metadata = TransactionMetadata::new(self, resolver, txn, auxiliary_info)?;

        let vm_params = self.gas_params(log_context)?.vm.clone();

        let initial_balance = if self.features().is_account_abstraction_enabled()
            || self.features().is_derivable_account_abstraction_enabled()
        {
            vm_params.txn.max_aa_gas.min(txn.max_gas_amount().into())
        } else {
            txn.max_gas_amount().into()
        };

        let mut gas_meter = make_gas_meter(
            self.gas_feature_version(),
            vm_params,
            self.storage_gas_params(log_context)?.clone(),
            txn_metadata.txn_limits.as_ref(),
            initial_balance,
            code_storage,
        );

        let function_usage = self
            .function_usage
            .as_ref()
            .map(|sink| (Arc::clone(sink), new_transaction_calls_handle()));
        let async_runtime_checks = self.should_perform_async_runtime_checks_for_txn(txn);
        let (status, output) = match (&function_usage, async_runtime_checks) {
            (Some((sink, calls)), true) => self.execute_user_transaction_impl(
                resolver,
                code_storage,
                txn,
                txn_metadata,
                log_context,
                &mut gas_meter,
                FunctionUsageTraceRecorder::new(
                    FullTraceRecorder::new(),
                    Arc::clone(sink),
                    Arc::clone(calls),
                ),
            ),
            (Some((sink, calls)), false) => self.execute_user_transaction_impl(
                resolver,
                code_storage,
                txn,
                txn_metadata,
                log_context,
                &mut gas_meter,
                FunctionUsageTraceRecorder::new(
                    NoOpTraceRecorder,
                    Arc::clone(sink),
                    Arc::clone(calls),
                ),
            ),
            (None, true) => self.execute_user_transaction_impl(
                resolver,
                code_storage,
                txn,
                txn_metadata,
                log_context,
                &mut gas_meter,
                FullTraceRecorder::new(),
            ),
            (None, false) => self.execute_user_transaction_impl(
                resolver,
                code_storage,
                txn,
                txn_metadata,
                log_context,
                &mut gas_meter,
                NoOpTraceRecorder,
            ),
        };

        if let Some((sink, calls)) = function_usage {
            sink.record_transaction(finish_transaction_usage(
                calls,
                txn.committed_hash(),
                txn.sender(),
                txn.multisig_address(),
                output.status().clone(),
            ));
        }

        Ok((status, output, gas_meter))
    }

    /// Alternative entrypoint for user transaction execution that allows customization based on
    /// the production gas meter.
    ///
    /// This can be useful for off-chain applications that wants to perform additional
    /// measurements or analysis while preserving the production gas behavior.
    pub fn execute_user_transaction_with_modified_gas_meter<'a, G, M, F>(
        &self,
        resolver: &'a impl AptosMoveResolver,
        code_storage: &'a (impl AptosCodeStorage + BlockSynchronizationKillSwitch),
        txn: &SignedTransaction,
        log_context: &AdapterLogSchema,
        modify_gas_meter: F,
        auxiliary_info: &AuxiliaryInfo,
    ) -> Result<(VMStatus, VMOutput, G), VMStatus>
    where
        F: FnOnce(
            MemoryTrackedGasMeterImpl<
                StandardGasMeter<StandardGasAlgebra<'a, NoopBlockSynchronizationKillSwitch>>,
                M,
            >,
        ) -> G,
        G: AptosGasMeter,
        M: MemoryAlgebra,
    {
        self.execute_user_transaction_with_custom_gas_meter(
            resolver,
            code_storage,
            txn,
            log_context,
            |gas_feature_version,
             vm_gas_params,
             storage_gas_params,
             txn_limits_request,
             meter_balance,
             _maybe_block_synchronization_kill_switch| {
                modify_gas_meter(make_prod_gas_meter_impl::<_, M>(
                    gas_feature_version,
                    vm_gas_params,
                    storage_gas_params,
                    txn_limits_request,
                    meter_balance,
                    &NoopBlockSynchronizationKillSwitch {},
                    self.timed_features(),
                ))
            },
            auxiliary_info,
        )
    }

    /// Executes a user transaction using the production gas meter.
    pub fn execute_user_transaction(
        &self,
        resolver: &impl AptosMoveResolver,
        code_storage: &(impl AptosCodeStorage + BlockSynchronizationKillSwitch),
        txn: &SignedTransaction,
        log_context: &AdapterLogSchema,
        auxiliary_info: &AuxiliaryInfo,
    ) -> (VMStatus, VMOutput) {
        match self.execute_user_transaction_with_custom_gas_meter(
            resolver,
            code_storage,
            txn,
            log_context,
            |gas_feature_version,
             vm_gas_params,
             storage_gas_params,
             txn_limits_request,
             meter_balance,
             block_synchronization_kill_switch| {
                make_prod_gas_meter(
                    gas_feature_version,
                    vm_gas_params,
                    storage_gas_params,
                    txn_limits_request,
                    meter_balance,
                    block_synchronization_kill_switch,
                    self.timed_features(),
                )
            },
            auxiliary_info,
        ) {
            Ok((vm_status, vm_output, _gas_meter)) => (vm_status, vm_output),
            Err(vm_status) => {
                let vm_output = discarded_output(vm_status.status_code());
                (vm_status, vm_output)
            },
        }
    }

    fn execute_write_set(
        &self,
        resolver: &impl AptosMoveResolver,
        code_storage: &impl AptosCodeStorage,
        write_set_payload: &WriteSetPayload,
        txn_sender: Option<AccountAddress>,
        session_id: SessionId,
    ) -> Result<(VMChangeSet, ModuleWriteSet), VMStatus> {
        match write_set_payload {
            WriteSetPayload::Direct(change_set) => {
                // this transaction is never delayed field capable.
                // it requires restarting execution afterwards,
                // which allows it to be used as last transaction in delayed_field_enabled context.
                let (change_set, module_write_set) =
                    create_vm_change_set_with_module_write_set_when_delayed_field_optimization_disabled(
                        change_set.clone(),
                    );

                // validate_waypoint_change_set checks that this is true, so we only log here.
                if !Self::should_restart_execution(change_set.events()) {
                    // This invariant needs to hold irrespectively, so we log error always.
                    // but if we are in delayed_field_optimization_capable context, we cannot execute any transaction after this.
                    // as transaction afterwards would be executed assuming delayed fields are exchanged and
                    // resource groups are split, but WriteSetPayload::Direct has materialized writes,
                    // and so after executing this transaction versioned state is inconsistent.
                    error!(
                        "[aptos_vm] direct write set finished without requiring should_restart_execution");
                }

                Ok((change_set, module_write_set))
            },
            WriteSetPayload::Script { script, execute_as } => {
                let mut tmp_session = self.new_session(resolver, session_id, None);
                let senders = match txn_sender {
                    None => vec![serialized_signer(execute_as)],
                    Some(sender) => vec![serialized_signer(&sender), serialized_signer(execute_as)],
                };

                let traversal_storage = TraversalStorage::new();
                let mut traversal_context = TraversalContext::new(&traversal_storage);

                self.validate_and_execute_script(
                    &mut tmp_session,
                    &SerializedSigners::new(senders, None),
                    code_storage,
                    &mut UnmeteredGasMeter,
                    &mut traversal_context,
                    script,
                    &mut NoOpTraceRecorder,
                )?;

                let change_set_configs =
                    ChangeSetConfigs::unlimited_at_gas_feature_version(self.gas_feature_version());
                let change_set = tmp_session.finish(&change_set_configs, code_storage)?;

                // While scripts should be able to publish modules, this should be done through
                // native context, and so the module write set must always be empty.
                Ok((change_set, ModuleWriteSet::empty()))
            },
        }
    }

    fn read_change_set(
        &self,
        executor_view: &dyn ExecutorView,
        resource_group_view: &dyn ResourceGroupView,
        change_set: &VMChangeSet,
        module_write_set: &ModuleWriteSet,
    ) -> PartialVMResult<()> {
        // All Move executions satisfy the read-before-write property. Thus, we need to read each
        // access path that the write set is going to update (because the write set comes directly
        // form the transaction payload).
        for state_key in module_write_set.writes().keys() {
            executor_view.read_state_value(state_key).map_err(|err| {
                PartialVMError::new(StatusCode::STORAGE_ERROR)
                    .with_message(format!("Cannot read module at {:?}: {:?}", state_key, err))
            })?;
        }
        for (state_key, write_op) in change_set.resource_write_set().iter() {
            executor_view.get_resource_state_value(state_key, None)?;
            if let AbstractResourceWriteOp::WriteResourceGroup(group_write) = write_op {
                for (tag, (_, maybe_layout)) in group_write.inner_ops() {
                    resource_group_view.get_resource_from_group(
                        state_key,
                        tag,
                        maybe_layout.as_deref(),
                    )?;
                }
            }
        }

        Ok(())
    }

    fn validate_waypoint_change_set(
        events: &[(ContractEvent, Option<MoveTypeLayout>)],
        log_context: &AdapterLogSchema,
    ) -> Result<(), VMStatus> {
        let has_new_block_event = events
            .iter()
            .any(|(e, _)| e.event_key() == Some(&new_block_event_key()));
        let has_new_epoch_event = events.iter().any(|(e, _)| e.is_new_epoch_event());
        if has_new_block_event && has_new_epoch_event {
            Ok(())
        } else {
            error!(
                *log_context,
                "[aptos_vm] waypoint txn needs to emit new epoch and block"
            );
            Err(VMStatus::error(StatusCode::INVALID_WRITE_SET, None))
        }
    }

    pub(crate) fn process_waypoint_change_set(
        &self,
        resolver: &impl AptosMoveResolver,
        code_storage: &impl AptosCodeStorage,
        write_set_payload: WriteSetPayload,
        log_context: &AdapterLogSchema,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        // TODO: user specified genesis id to distinguish different genesis write sets
        let genesis_id = HashValue::zero();
        let (change_set, module_write_set) = self.execute_write_set(
            resolver,
            code_storage,
            &write_set_payload,
            Some(account_config::reserved_vm_address()),
            SessionId::genesis(genesis_id),
        )?;

        Self::validate_waypoint_change_set(change_set.events(), log_context)?;
        self.read_change_set(
            resolver.as_executor_view(),
            resolver.as_resource_group_view(),
            &change_set,
            &module_write_set,
        )
        .map_err(|e| e.finish(Location::Undefined).into_vm_status())?;

        SYSTEM_TRANSACTIONS_EXECUTED.inc();

        let output = VMOutput::new(
            change_set,
            module_write_set,
            FeeStatement::zero(),
            TransactionStatus::Keep(ExecutionStatus::Success),
        );
        Ok((VMStatus::Executed, output))
    }

    fn process_block_prologue(
        &self,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        block_metadata: BlockMetadata,
        log_context: &AdapterLogSchema,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        fail_point!("move_adapter::process_block_prologue", |_| {
            Err(VMStatus::error(
                StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR,
                None,
            ))
        });

        let mut gas_meter = UnmeteredGasMeter;
        let mut session = self.new_session(resolver, SessionId::block_meta(&block_metadata), None);

        let args = serialize_values(
            &block_metadata.get_prologue_move_args(account_config::reserved_vm_address()),
        );

        let traversal_storage = TraversalStorage::new();
        let mut traversal_context = TraversalContext::new(&traversal_storage);

        session
            .execute_function_bypass_visibility(
                &BLOCK_MODULE,
                BLOCK_PROLOGUE,
                vec![],
                args,
                &mut gas_meter,
                &mut traversal_context,
                module_storage,
            )
            .map(|_return_vals| ())
            .or_else(|e| {
                expect_only_successful_execution(e, BLOCK_PROLOGUE.as_str(), log_context)
            })?;
        SYSTEM_TRANSACTIONS_EXECUTED.inc();

        let output = get_system_transaction_output(
            session,
            module_storage,
            &self.storage_gas_params(log_context)?.change_set_configs,
        )?;
        Ok((VMStatus::Executed, output))
    }

    fn process_block_prologue_ext(
        &self,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        block_metadata_ext: BlockMetadataExt,
        log_context: &AdapterLogSchema,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        fail_point!("move_adapter::process_block_prologue_ext", |_| {
            Err(VMStatus::error(
                StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR,
                None,
            ))
        });

        let mut gas_meter = UnmeteredGasMeter;
        let mut session = self.new_session(
            resolver,
            SessionId::block_meta_ext(&block_metadata_ext),
            None,
        );

        // Extract common fields and determine which function to call
        let (function_name, args) = match block_metadata_ext {
            BlockMetadataExt::V0(_) => unreachable!(),
            BlockMetadataExt::V1(v1) => {
                let args = vec![
                    MoveValue::Signer(AccountAddress::ZERO), // Run as 0x0
                    MoveValue::Address(AccountAddress::from_bytes(v1.id.to_vec()).unwrap()),
                    MoveValue::U64(v1.epoch),
                    MoveValue::U64(v1.round),
                    MoveValue::Address(v1.proposer),
                    v1.failed_proposer_indices
                        .into_iter()
                        .map(|i| i as u64)
                        .collect::<Vec<_>>()
                        .as_move_value(),
                    v1.previous_block_votes_bitvec.as_move_value(),
                    MoveValue::U64(v1.timestamp_usecs),
                    v1.randomness
                        .as_ref()
                        .map(Randomness::randomness_cloned)
                        .as_move_value(),
                ];
                (BLOCK_PROLOGUE_EXT, args)
            },
            BlockMetadataExt::V2(v2) => {
                let args = vec![
                    MoveValue::Signer(AccountAddress::ZERO), // Run as 0x0
                    MoveValue::Address(AccountAddress::from_bytes(v2.id.to_vec()).unwrap()),
                    MoveValue::U64(v2.epoch),
                    MoveValue::U64(v2.round),
                    MoveValue::Address(v2.proposer),
                    v2.failed_proposer_indices
                        .into_iter()
                        .map(|i| i as u64)
                        .collect::<Vec<_>>()
                        .as_move_value(),
                    v2.previous_block_votes_bitvec.as_move_value(),
                    MoveValue::U64(v2.timestamp_usecs),
                    v2.randomness
                        .as_ref()
                        .map(Randomness::randomness_cloned)
                        .as_move_value(),
                    v2.decryption_key
                        .as_ref()
                        .map(BlockTxnDecryptionKey::decryption_key_cloned)
                        .as_move_value(),
                ];
                (BLOCK_PROLOGUE_EXT_V2, args)
            },
            BlockMetadataExt::V3(v3) => {
                let args = vec![
                    MoveValue::Signer(AccountAddress::ZERO), // Run as 0x0
                    MoveValue::Address(AccountAddress::from_bytes(v3.id.to_vec()).unwrap()),
                    MoveValue::U64(v3.epoch),
                    MoveValue::U64(v3.round),
                    MoveValue::Address(v3.proposer),
                    v3.failed_proposer_indices
                        .into_iter()
                        .map(|i| i as u64)
                        .collect::<Vec<_>>()
                        .as_move_value(),
                    v3.previous_block_votes_bitvec.as_move_value(),
                    MoveValue::U64(v3.timestamp_usecs),
                    v3.randomness
                        .as_ref()
                        .map(Randomness::randomness_cloned)
                        .as_move_value(),
                    v3.decryption_payload
                        .as_ref()
                        .map(|p| p.key.decryption_key_cloned())
                        .as_move_value(),
                    v3.decryption_payload
                        .as_ref()
                        .map(|p| p.decryption_round)
                        .as_move_value(),
                ];
                (BLOCK_PROLOGUE_EXT_V3, args)
            },
        };

        let traversal_storage = TraversalStorage::new();
        let mut traversal_context = TraversalContext::new(&traversal_storage);

        session
            .execute_function_bypass_visibility(
                &BLOCK_MODULE,
                function_name,
                vec![],
                serialize_values(&args),
                &mut gas_meter,
                &mut traversal_context,
                module_storage,
            )
            .map(|_return_vals| ())
            .or_else(|e| {
                expect_only_successful_execution(e, function_name.as_str(), log_context)
            })?;
        SYSTEM_TRANSACTIONS_EXECUTED.inc();

        let output = get_system_transaction_output(
            session,
            module_storage,
            &self.storage_gas_params(log_context)?.change_set_configs,
        )?;
        Ok((VMStatus::Executed, output))
    }

    fn process_block_epilogue(
        &self,
        resolver: &impl AptosMoveResolver,
        module_storage: &impl AptosModuleStorage,
        block_epilogue: BlockEpiloguePayload,
        log_context: &AdapterLogSchema,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        let (block_id, fee_distribution, to_make_hot) = match block_epilogue {
            BlockEpiloguePayload::V0 { .. } => {
                let status = TransactionStatus::Keep(ExecutionStatus::Success);
                let output = VMOutput::empty_with_status(status);
                return Ok((VMStatus::Executed, output));
            },
            BlockEpiloguePayload::V1 {
                block_id,
                block_end_info,
                fee_distribution,
            } => {
                let (_, to_make_hot) = block_end_info.into_parts();
                (block_id, fee_distribution, to_make_hot)
            },
            BlockEpiloguePayload::V2 {
                block_id,
                fee_distribution,
                to_make_hot,
                ..
            } => (block_id, fee_distribution, to_make_hot),
        };

        let mut gas_meter = UnmeteredGasMeter;
        let mut session = self.new_session(resolver, SessionId::block_epilogue(block_id), None);

        let (validator_indices, amounts) = match fee_distribution {
            FeeDistribution::V0 { amount } => amount
                .into_iter()
                .map(|(validator_index, amount)| {
                    (MoveValue::U64(validator_index), MoveValue::U64(amount))
                })
                .unzip(),
        };

        let args = vec![
            MoveValue::Signer(AccountAddress::ZERO), // Run as 0x0
            MoveValue::Vector(validator_indices),
            MoveValue::Vector(amounts),
        ];

        let traversal_storage = TraversalStorage::new();
        let mut traversal_context = TraversalContext::new(&traversal_storage);

        let mut output = match session
            .execute_function_bypass_visibility(
                &BLOCK_MODULE,
                BLOCK_EPILOGUE,
                vec![],
                serialize_values(&args),
                &mut gas_meter,
                &mut traversal_context,
                module_storage,
            )
            .map(|_return_vals| ())
            .or_else(|e| expect_only_successful_execution(e, BLOCK_EPILOGUE.as_str(), log_context))
        {
            Ok(_) => get_system_transaction_output(
                session,
                module_storage,
                &self.storage_gas_params(log_context)?.change_set_configs,
            )?,
            Err(e) => {
                error!(
                    "Unexpected error from BlockEpilogue txn: {e:?}, fallback to return success."
                );
                let status = TransactionStatus::Keep(ExecutionStatus::Success);
                VMOutput::empty_with_status(status)
            },
        };

        SYSTEM_TRANSACTIONS_EXECUTED.inc();

        // Taken from the payload rather than recomputed, so re-execution during state sync
        // reproduces the promotions decided when the block was executed. `AptosExecutorTask`
        // then adds the keys the epilogue itself reads.
        output.set_hotness(to_make_hot);
        Ok((VMStatus::Executed, output))
    }

    pub fn execute_view_function(
        state_view: &impl StateView,
        module_id: ModuleId,
        func_name: Identifier,
        type_args: Vec<TypeTag>,
        arguments: Vec<Vec<u8>>,
        max_gas_amount: u64,
    ) -> ViewFunctionOutput {
        let (output, _) = Self::run_view_function(
            state_view,
            module_id,
            func_name,
            type_args,
            arguments,
            max_gas_amount,
            |gas_feature_version, vm_gas_params, storage_gas_params, timed_features| {
                make_prod_gas_meter(
                    gas_feature_version,
                    vm_gas_params,
                    storage_gas_params,
                    None,
                    max_gas_amount.into(),
                    &NoopBlockSynchronizationKillSwitch {},
                    timed_features,
                )
            },
        );
        output
    }

    /// Alternative entrypoint for view function execution that allows customization
    /// based on the production gas meter.
    ///
    /// This can be useful for gas profiling while preserving the production gas behavior.
    /// Returns the view function output along with the modified gas meter (or `None` if
    /// gas parameter loading failed before the meter could be created).
    pub fn execute_view_function_with_modified_gas_meter<G, M, F>(
        state_view: &impl StateView,
        module_id: ModuleId,
        func_name: Identifier,
        type_args: Vec<TypeTag>,
        arguments: Vec<Vec<u8>>,
        max_gas_amount: u64,
        modify_gas_meter: F,
    ) -> (ViewFunctionOutput, Option<G>)
    where
        F: FnOnce(
            MemoryTrackedGasMeterImpl<
                StandardGasMeter<StandardGasAlgebra<'static, NoopBlockSynchronizationKillSwitch>>,
                M,
            >,
        ) -> G,
        G: AptosGasMeter,
        M: MemoryAlgebra,
    {
        Self::run_view_function(
            state_view,
            module_id,
            func_name,
            type_args,
            arguments,
            max_gas_amount,
            |gas_feature_version, vm_gas_params, storage_gas_params, timed_features| {
                let gas_meter = make_prod_gas_meter_impl::<_, M>(
                    gas_feature_version,
                    vm_gas_params,
                    storage_gas_params,
                    None,
                    max_gas_amount.into(),
                    &NoopBlockSynchronizationKillSwitch {},
                    timed_features,
                );
                modify_gas_meter(gas_meter)
            },
        )
    }

    /// Common execution logic for view functions: loads gas parameters, creates the gas
    /// meter via the provided closure, runs the function, and processes the result into
    /// a [`ViewFunctionOutput`].
    ///
    /// Returns the output along with the gas meter (or `None` if gas parameter loading
    /// failed before the meter could be created).
    fn run_view_function<G: AptosGasMeter>(
        state_view: &impl StateView,
        module_id: ModuleId,
        func_name: Identifier,
        type_args: Vec<TypeTag>,
        arguments: Vec<Vec<u8>>,
        max_gas_amount: u64,
        make_gas_meter: impl FnOnce(u64, VMGasParameters, StorageGasParameters, &TimedFeatures) -> G,
    ) -> (ViewFunctionOutput, Option<G>) {
        let env = AptosEnvironment::new(state_view);
        let vm = AptosVM::new(&env);

        let log_context = AdapterLogSchema::new(state_view.id(), 0);

        let vm_gas_params = match vm.gas_params(&log_context) {
            Ok(gas_params) => gas_params.vm.clone(),
            Err(err) => {
                return (
                    ViewFunctionOutput::new_error_message(
                        format!("{}", err),
                        Some(err.status_code()),
                        0,
                    ),
                    None,
                )
            },
        };
        let storage_gas_params = match vm.storage_gas_params(&log_context) {
            Ok(gas_params) => gas_params.clone(),
            Err(err) => {
                return (
                    ViewFunctionOutput::new_error_message(
                        format!("{}", err),
                        Some(err.status_code()),
                        0,
                    ),
                    None,
                )
            },
        };

        let mut gas_meter = make_gas_meter(
            vm.gas_feature_version(),
            vm_gas_params,
            storage_gas_params,
            vm.timed_features(),
        );

        let resolver = state_view.as_move_resolver();
        let module_storage = state_view.as_aptos_code_storage(&env);

        let mut session = vm.new_session(&resolver, SessionId::Void, None);

        let traversal_storage = TraversalStorage::new();
        let mut traversal_context = TraversalContext::new(&traversal_storage);
        let execution_result = Self::execute_view_function_in_vm(
            &mut session,
            &vm,
            module_id,
            func_name,
            type_args,
            arguments,
            &mut gas_meter,
            &mut traversal_context,
            &module_storage,
        );
        let gas_used = Self::gas_used(max_gas_amount.into(), &gas_meter);
        let output = match execution_result {
            Ok(result) => ViewFunctionOutput::new(Ok(result), gas_used),
            Err(e) => {
                let vm_status = e.clone().into_vm_status();
                match vm_status {
                    VMStatus::MoveAbort { .. } => {},
                    _ => {
                        let message = e
                            .message()
                            .map(|m| m.to_string())
                            .unwrap_or_else(|| e.to_string());
                        return (
                            ViewFunctionOutput::new_error_message(
                                message,
                                Some(vm_status.status_code()),
                                gas_used,
                            ),
                            Some(gas_meter),
                        );
                    },
                }
                let txn_status = TransactionStatus::from_vm_status(
                    vm_status.clone(),
                    vm.features(),
                    vm.gas_feature_version() >= RELEASE_V1_38,
                );
                let execution_status = match txn_status {
                    TransactionStatus::Keep(status) => status,
                    _ => ExecutionStatus::MiscellaneousError(Some(vm_status.status_code())),
                };
                let status_with_abort_info = vm.inject_abort_info_if_available(
                    &module_storage,
                    &traversal_context,
                    &log_context,
                    execution_status,
                );
                ViewFunctionOutput::new_move_abort_error(
                    status_with_abort_info,
                    Some(vm_status.status_code()),
                    gas_used,
                )
            },
        };
        (output, Some(gas_meter))
    }

    fn gas_used(max_gas_amount: Gas, gas_meter: &impl AptosGasMeter) -> u64 {
        max_gas_amount
            .checked_sub(gas_meter.balance())
            .expect("Balance should always be less than or equal to max gas amount")
            .into()
    }

    fn execute_view_function_in_vm(
        session: &mut SessionExt<impl AptosMoveResolver>,
        vm: &AptosVM,
        module_id: ModuleId,
        func_name: Identifier,
        ty_args: Vec<TypeTag>,
        arguments: Vec<Vec<u8>>,
        gas_meter: &mut impl AptosGasMeter,
        traversal_context: &mut TraversalContext,
        module_storage: &impl AptosModuleStorage,
    ) -> Result<Vec<Vec<u8>>, VMError> {
        dispatch_loader!(module_storage, loader, {
            let func = loader.load_instantiated_function(
                &LegacyLoaderConfig::unmetered(),
                gas_meter,
                traversal_context,
                &module_id,
                &func_name,
                &ty_args,
            )?;

            let metadata = get_metadata(&func.owner_as_module()?.metadata);

            let arguments = view_function::validate_view_function(
                session,
                &loader,
                gas_meter,
                traversal_context,
                arguments,
                func_name.as_ident_str(),
                &func,
                metadata.as_deref(),
                vm.features().is_enabled(FeatureFlag::STRUCT_CONSTRUCTORS),
            )
            .map_err(|e| e.finish(Location::Module(module_id)))?;

            let result = session.execute_loaded_function(
                func,
                arguments,
                gas_meter,
                traversal_context,
                &loader,
                // No need to record any traces for view functions.
                &mut NoOpTraceRecorder,
            )?;

            Ok(result
                .return_values
                .into_iter()
                .map(|(bytes, _ty)| bytes)
                .collect::<Vec<_>>())
        })
    }

    fn run_prologue_with_payload(
        &self,
        session: &mut SessionExt<impl AptosMoveResolver>,
        module_storage: &impl ModuleStorage,
        serialized_signers: &SerializedSigners,
        executable: TransactionExecutableRef,
        extra_config: TransactionExtraConfig,
        txn_data: &TransactionMetadata,
        log_context: &AdapterLogSchema,
        traversal_context: &mut TraversalContext,
    ) -> Result<(), VMStatus> {
        check_gas(
            self.gas_params(log_context)?,
            self.gas_feature_version(),
            session.resolver,
            module_storage,
            txn_data,
            self.features(),
            log_context,
        )?;
        if executable.is_empty() && !extra_config.is_multisig() {
            return Err(VMStatus::error(
                StatusCode::EMPTY_PAYLOAD_PROVIDED,
                Some("Empty provided for a non-multisig transaction".to_string()),
            ));
        }

        if executable.is_script()
            && extra_config.is_multisig()
            && !self.features().is_multisig_script_enabled()
        {
            return Err(VMStatus::error(
                StatusCode::FEATURE_UNDER_GATING,
                Some("Script payload not yet supported for multisig transactions".to_string()),
            ));
        }

        // Runs script prologue for all transaction types including multisig
        transaction_validation::run_script_prologue(
            session,
            module_storage,
            serialized_signers,
            txn_data,
            self.features(),
            log_context,
            traversal_context,
            self.is_simulation,
        )?;

        if let Some(multisig_address) = extra_config.multisig_address() {
            // Once "simulation_enhancement" is enabled, the simulation path also validates the
            // multisig transaction by running the multisig prologue.
            if !self.is_simulation
                || self
                    .features()
                    .is_transaction_simulation_enhancement_enabled()
            {
                transaction_validation::run_multisig_prologue(
                    session,
                    module_storage,
                    txn_data,
                    executable,
                    multisig_address,
                    self.features(),
                    log_context,
                    traversal_context,
                )?
            }
        }
        Ok(())
    }

    pub fn should_restart_execution(events: &[(ContractEvent, Option<MoveTypeLayout>)]) -> bool {
        events.iter().any(|(event, _)| event.is_new_epoch_event())
    }

    /// Executes a single transaction (including user transactions, block
    /// metadata and state checkpoint, etc.).
    /// *Precondition:* VM has to be instantiated in execution mode.
    pub fn execute_single_transaction(
        &self,
        txn: &SignatureVerifiedTransaction,
        resolver: &impl AptosMoveResolver,
        code_storage: &(impl AptosCodeStorage + BlockSynchronizationKillSwitch),
        log_context: &AdapterLogSchema,
        auxiliary_info: &AuxiliaryInfo,
    ) -> Result<(VMStatus, VMOutput), VMStatus> {
        assert!(!self.is_simulation, "VM has to be created for execution");

        if let SignatureVerifiedTransaction::Invalid(_) = txn {
            let vm_status = VMStatus::error(StatusCode::INVALID_SIGNATURE, None);
            let discarded_output = discarded_output(vm_status.status_code());
            return Ok((vm_status, discarded_output));
        }

        Ok(match txn.expect_valid() {
            Transaction::BlockMetadata(block_metadata) => {
                fail_point!("aptos_vm::execution::block_metadata");
                let (vm_status, output) = self.process_block_prologue(
                    resolver,
                    code_storage,
                    block_metadata.clone(),
                    log_context,
                )?;
                (vm_status, output)
            },
            Transaction::BlockMetadataExt(block_metadata_ext) => {
                fail_point!("aptos_vm::execution::block_metadata_ext");
                let (vm_status, output) = self.process_block_prologue_ext(
                    resolver,
                    code_storage,
                    block_metadata_ext.clone(),
                    log_context,
                )?;
                (vm_status, output)
            },
            Transaction::GenesisTransaction(write_set_payload) => {
                let (vm_status, output) = self.process_waypoint_change_set(
                    resolver,
                    code_storage,
                    write_set_payload.clone(),
                    log_context,
                )?;
                (vm_status, output)
            },
            Transaction::UserTransaction(txn) => {
                fail_point!("aptos_vm::execution::user_transaction");
                let _timer = TXN_TOTAL_SECONDS.start_timer();
                let (vm_status, output) = self.execute_user_transaction(
                    resolver,
                    code_storage,
                    txn,
                    log_context,
                    auxiliary_info,
                );

                if let StatusType::InvariantViolation = vm_status.status_type() {
                    match vm_status.status_code() {
                        // Type resolution failure can be triggered by user input when providing a bad type argument, skip this case.
                        StatusCode::TYPE_RESOLUTION_FAILURE
                        if vm_status.sub_status()
                            == Some(move_core_types::vm_status::sub_status::type_resolution_failure::EUSER_TYPE_LOADING_FAILURE) => {},
                        // The known Move function failure and type resolution failure could be a result of speculative execution. Use speculative logger.
                        StatusCode::UNEXPECTED_ERROR_FROM_KNOWN_MOVE_FUNCTION
                        | StatusCode::TYPE_RESOLUTION_FAILURE => {
                            speculative_error!(
                                log_context,
                                format!(
                                    "[aptos_vm] Transaction breaking invariant violation: {:?}\ntxn: {:?}",
                                    vm_status,
                                    bcs::to_bytes::<SignedTransaction>(txn),
                                ),
                            );
                        },
                        // Paranoid mode failure. We need to be alerted about this ASAP.
                        StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR
                        if vm_status.sub_status()
                            == Some(unknown_invariant_violation::EPARANOID_FAILURE) =>
                            {
                                error!(
                                *log_context,
                                "[aptos_vm] Transaction breaking paranoid mode: {:?}\ntxn: {:?}",
                                vm_status,
                                bcs::to_bytes::<SignedTransaction>(txn),
                            );
                            },
                        // Paranoid mode failure but with reference counting
                        StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR
                        if vm_status.sub_status()
                            == Some(unknown_invariant_violation::EREFERENCE_COUNTING_FAILURE) =>
                            {
                                error!(
                                *log_context,
                                "[aptos_vm] Transaction breaking paranoid mode: {:?}\ntxn: {:?}",
                                vm_status,
                                bcs::to_bytes::<SignedTransaction>(txn),
                            );
                            },
                        // Paranoid mode failure but with reference safety checks
                        StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR
                        if matches!(
                            vm_status.sub_status(),
                            Some(
                                unknown_invariant_violation::EREFERENCE_SAFETY_FAILURE
                                | unknown_invariant_violation::EINDEXED_REF_TAG_MISMATCH
                            )
                        ) =>
                        {
                            error!(
                            *log_context,
                            "[aptos_vm] Transaction breaking paranoid reference safety check (including enum tag guard). txn: {:?}, status: {:?}",
                            bcs::to_bytes::<SignedTransaction>(txn),
                            vm_status,
                            );
                        }
                        // Ignore DelayedFields speculative errors as it can be intentionally triggered by parallel execution.
                        StatusCode::SPECULATIVE_EXECUTION_ABORT_ERROR => (),
                        // We will log the rest of invariant violation directly with regular logger as they shouldn't happen.
                        //
                        // TODO: Add different counters for the error categories here.
                        _ => {
                            error!(
                                *log_context,
                                "[aptos_vm] Transaction breaking invariant violation: {:?}\ntxn: {:?}, ",
                                vm_status,
                                bcs::to_bytes::<SignedTransaction>(txn),
                            );
                        },
                    }
                }

                // Increment the counter for user transactions executed.
                let counter_label = match output.status() {
                    TransactionStatus::Keep(_) => Some("success"),
                    TransactionStatus::Discard(_) => Some("discarded"),
                    TransactionStatus::Retry => None,
                };
                if let Some(label) = counter_label {
                    USER_TRANSACTIONS_EXECUTED.inc_with(&[label]);
                }
                (vm_status, output)
            },
            Transaction::StateCheckpoint(_) => {
                let status = TransactionStatus::Keep(ExecutionStatus::Success);
                let output = VMOutput::empty_with_status(status);
                (VMStatus::Executed, output)
            },
            Transaction::BlockEpilogue(block_epilogue) => self.process_block_epilogue(
                resolver,
                code_storage,
                block_epilogue.clone(),
                log_context,
            )?,
            Transaction::ValidatorTransaction(txn) => {
                let (vm_status, output) = self.process_validator_transaction(
                    resolver,
                    code_storage,
                    // TODO: Remove this clone operation
                    txn.clone(),
                    log_context,
                )?;
                (vm_status, output)
            },
        })
    }
}

// TODO - move out from this file?

/// Production implementation of VMBlockExecutor.
///
/// Transaction execution: AptosVM
/// Executing conflicts: in the input order, via BlockSTM,
/// State: BlockSTM-provided MVHashMap-based view with caching
pub struct AptosVMBlockExecutor {
    /// Manages module cache and execution environment of this block executor. Users of executor
    /// must use manager's API to ensure the correct state of caches.
    module_cache_manager: AptosModuleCacheManager,
}

impl AptosVMBlockExecutor {
    /// Builds the local execution config from process-global VM settings.
    fn default_local_config() -> BlockExecutorLocalConfig {
        BlockExecutorLocalConfig {
            blockstm_v2: AptosVM::get_blockstm_v2_enabled(),
            concurrency_level: AptosVM::get_concurrency_level(),
            allow_fallback: true,
            discard_failed_blocks: AptosVM::get_discard_failed_blocks(),
            module_cache_config: BlockExecutorModuleCacheLocalConfig::default(),
            enable_pre_write: AptosVM::get_enable_pre_write(),
        }
    }

    /// Creates a new block executor whose blocks run with the given local config
    /// instead of the process-global VM settings.
    pub fn new_with_local_config(local_config: BlockExecutorLocalConfig) -> Self {
        Self {
            module_cache_manager: AptosModuleCacheManager::new(local_config),
        }
    }

    /// Executes transactions with the specified onchain config and returns output for each
    /// one of them.
    fn execute_block_with_config(
        &self,
        txn_provider: &DefaultTxnProvider<SignatureVerifiedTransaction, AuxiliaryInfo>,
        state_view: &(impl StateView + Sync),
        onchain_config: BlockExecutorConfigFromOnchain,
        transaction_slice_metadata: TransactionSliceMetadata,
    ) -> BlockExecutionResult<SignatureVerifiedTransaction, TransactionOutput> {
        fail_point!("aptos_vm_block_executor::execute_block_with_config", |_| {
            use aptos_types::transaction::BlockError;
            Err(BlockError::new(
                "fail point: aptos_vm_block_executor::execute_block_with_config".to_string(),
            ))
        });

        let log_context = AdapterLogSchema::new(state_view.id(), 0);
        let num_txns = txn_provider.num_txns();
        debug!(
            log_context,
            "Executing block, transaction count: {}", num_txns
        );

        let result = AptosVMBlockExecutorWrapper::execute_block::<
            _,
            NoOpTransactionCommitHook<VMStatus>,
            DefaultTxnProvider<SignatureVerifiedTransaction, AuxiliaryInfo>,
        >(
            txn_provider,
            state_view,
            &self.module_cache_manager,
            BlockExecutorConfig {
                local: self.module_cache_manager.local_config().clone(),
                onchain: onchain_config,
            },
            transaction_slice_metadata,
            None,
        );
        if result.is_ok() {
            // Record the histogram count for transactions per block.
            BLOCK_TRANSACTION_COUNT.observe(num_txns as f64);
        }
        result
    }
}

impl VMBlockExecutor for AptosVMBlockExecutor {
    fn new() -> Self {
        Self::new_with_local_config(Self::default_local_config())
    }

    fn execute_block(
        &self,
        txn_provider: &DefaultTxnProvider<SignatureVerifiedTransaction, AuxiliaryInfo>,
        state_view: &(impl StateView + Sync),
        onchain_config: BlockExecutorConfigFromOnchain,
        transaction_slice_metadata: TransactionSliceMetadata,
    ) -> BlockExecutionResult<SignatureVerifiedTransaction, TransactionOutput> {
        self.execute_block_with_config(
            txn_provider,
            state_view,
            onchain_config,
            transaction_slice_metadata,
        )
    }

    fn execute_block_sharded<S: StateView + Sync + Send + 'static, C: ExecutorClient<S>>(
        sharded_block_executor: &ShardedBlockExecutor<S, C>,
        transactions: PartitionedTransactions,
        state_view: Arc<S>,
        onchain_config: BlockExecutorConfigFromOnchain,
    ) -> Result<Vec<TransactionOutput>, VMStatus> {
        let log_context = AdapterLogSchema::new(state_view.id(), 0);
        info!(
            log_context,
            "Executing block, transaction count: {}",
            transactions.num_txns()
        );

        let count = transactions.num_txns();
        let ret = sharded_block_executor.execute_block(
            state_view,
            transactions,
            AptosVM::get_concurrency_level(),
            onchain_config,
        );
        if ret.is_ok() {
            // Record the histogram count for transactions per block.
            BLOCK_TRANSACTION_COUNT.observe(count as f64);
        }
        ret
    }
}

impl VMValidator for AptosVM {
    /// Determine if a transaction is valid. Will return `None` if the transaction is accepted,
    /// `Some(Err)` if the VM rejects it, with `Err` as an error code. Verification performs the
    /// following steps:
    /// 1. The signature on the `SignedTransaction` matches the public key included in the
    ///    transaction
    /// 2. The script to be executed is under given specific configuration.
    /// 3. Invokes `Account.prologue`, which checks properties such as the transaction has the
    /// right sequence number and the sender has enough balance to pay for the gas.
    /// TBD:
    /// 1. Transaction arguments matches the main function's type signature.
    ///    We don't check this item for now and would execute the check at execution time.
    fn validate_transaction(
        &self,
        transaction: SignedTransaction,
        state_view: &impl StateView,
        module_storage: &impl ModuleStorage,
    ) -> VMValidatorResult {
        let _timer = TXN_VALIDATION_SECONDS.start_timer();
        let log_context = AdapterLogSchema::new(state_view.id(), 0);

        if let Err(err) = self.check_authenticator_features(transaction.authenticator_ref()) {
            return VMValidatorResult::error(err.status_code());
        }

        if !self
            .features()
            .is_enabled(FeatureFlag::ALLOW_SERIALIZED_SCRIPT_ARGS)
        {
            if let Ok(TransactionExecutableRef::Script(script)) =
                transaction.payload().executable_ref()
            {
                for arg in script.args() {
                    if let TransactionArgument::Serialized(_) = arg {
                        return VMValidatorResult::error(StatusCode::FEATURE_UNDER_GATING);
                    }
                }
            }
        }

        if transaction.payload().is_encrypted_variant()
            && !self.features().is_encrypted_transactions_enabled()
        {
            return VMValidatorResult::error(StatusCode::FEATURE_UNDER_GATING);
        }

        let Ok(txn) = transaction.check_signature() else {
            return VMValidatorResult::error(StatusCode::INVALID_SIGNATURE);
        };
        let auxiliary_info = AuxiliaryInfo::new_timestamp_not_yet_assigned(0);
        let resolver = self.as_move_resolver(&state_view);
        let txn_data = match TransactionMetadata::new(self, &resolver, &txn, &auxiliary_info) {
            Ok(data) => data,
            Err(err) => {
                return VMValidatorResult::new(Some(err.status_code()), 0);
            },
        };

        let mut session = self.new_session(
            &resolver,
            txn_data.prologue_session_id(),
            Some(txn_data.as_user_transaction_context()),
        );

        let vm_params = match self.gas_params(&log_context) {
            Ok(vm_params) => vm_params.vm.clone(),
            Err(err) => {
                return VMValidatorResult::new(Some(err.status_code()), 0);
            },
        };

        let storage_gas_params = match self.storage_gas_params(&log_context) {
            Ok(storage_params) => storage_params.clone(),
            Err(err) => {
                return VMValidatorResult::new(Some(err.status_code()), 0);
            },
        };

        let initial_balance = if self.features().is_account_abstraction_enabled()
            || self.features().is_derivable_account_abstraction_enabled()
        {
            vm_params.txn.max_aa_gas.min(txn_data.max_gas_amount())
        } else {
            txn_data.max_gas_amount()
        };

        let mut gas_meter = make_prod_gas_meter(
            self.gas_feature_version(),
            vm_params,
            storage_gas_params,
            txn_data.txn_limits.as_ref(),
            initial_balance,
            &NoopBlockSynchronizationKillSwitch {},
            self.timed_features(),
        );
        let storage = TraversalStorage::new();

        // Increment the counter for transactions verified.
        let (counter_label, result) = match self.validate_signed_transaction(
            &mut session,
            module_storage,
            &txn,
            &txn_data,
            &log_context,
            &mut TraversalContext::new(&storage),
            &mut gas_meter,
        ) {
            Err(err) if err.status_code() != StatusCode::SEQUENCE_NUMBER_TOO_NEW => (
                "failure",
                VMValidatorResult::new(Some(err.status_code()), 0),
            ),
            _ => (
                "success",
                VMValidatorResult::new(None, txn.gas_unit_price()),
            ),
        };

        TRANSACTIONS_VALIDATED.inc_with(&[counter_label]);

        if txn.is_encrypted_txn() {
            info!(
                "Encrypted transaction detected. txn_hash={}, sender={}, result={:?}",
                txn.committed_hash(),
                txn.sender(),
                result,
            );
        }

        result
    }
}

// Ensure encapsulation of AptosVM APIs by using a wrapper.
pub struct AptosSimulationVM;

impl AptosSimulationVM {
    /// Patch the randomness seed for simulation because the seed is not being generated
    /// when the block doesn't need it
    fn patch_randomness_seed<'a, S: ExecutorView>(
        base_view: &'a StorageAdapter<'a, S>,
    ) -> ExecutorViewWithChangeSet<'a> {
        let state_key = StateKey::resource(
            &AccountAddress::ONE,
            &StructTag::from_str("0x1::randomness::PerBlockRandomness").expect("should be valid"),
        )
        .expect("should succeed");
        let mut seed = vec![0u8; 32];
        rand::thread_rng().fill_bytes(&mut seed);
        let write_op = AbstractResourceWriteOp::Write(
            WriteOp::legacy_creation(
                bcs::to_bytes(&PerBlockRandomness {
                    epoch: 0,
                    round: 0,
                    seed: Some(seed),
                })
                .expect("should succeed")
                .into(),
            ),
            false,
        );
        let patch_change_set = VMChangeSet::new(
            BTreeMap::from([(state_key, write_op)]),
            vec![],
            BTreeMap::new(),
        );
        let executor_view = base_view.as_executor_view();
        let group_view = base_view.as_resource_group_view();
        ExecutorViewWithChangeSet::new(executor_view, group_view, patch_change_set)
    }

    /// Simulates a signed transaction (i.e., executes it without performing
    /// signature verification) on a newly created VM instance.
    /// *Precondition:* the transaction must **not** have a valid signature.
    pub fn create_vm_and_simulate_signed_transaction(
        transaction: &SignedTransaction,
        state_view: &impl StateView,
    ) -> (VMStatus, TransactionOutput) {
        assert_err!(
            transaction.verify_signature(),
            "Simulated transaction should not have a valid signature"
        );

        let env = AptosEnvironment::new(state_view);
        let mut vm = AptosVM::new(&env);
        vm.is_simulation = true;

        let log_context = AdapterLogSchema::new(state_view.id(), 0);
        let original_view = state_view.as_move_resolver();
        let patched_view = Self::patch_randomness_seed(&original_view);
        let resolver = vm.as_move_resolver(&patched_view);
        let code_storage = state_view.as_aptos_code_storage(&env);

        let (vm_status, vm_output) = vm.execute_user_transaction(
            &resolver,
            &code_storage,
            transaction,
            &log_context,
            &AuxiliaryInfo::new_timestamp_not_yet_assigned(0),
        );
        let txn_output = vm_output
            .into_transaction_output()
            .expect("Converting to transaction output should never fail");
        (vm_status, txn_output)
    }
}

fn create_account_if_does_not_exist(
    session: &mut SessionExt<impl AptosMoveResolver>,
    module_storage: &impl AptosModuleStorage,
    gas_meter: &mut impl GasMeter,
    account: AccountAddress,
    traversal_context: &mut TraversalContext,
) -> VMResult<()> {
    session.execute_function_bypass_visibility(
        &ACCOUNT_MODULE,
        CREATE_ACCOUNT_IF_DOES_NOT_EXIST,
        vec![],
        serialize_values(&vec![MoveValue::Address(account)]),
        gas_meter,
        traversal_context,
        module_storage,
    )?;
    Ok(())
}

fn dispatchable_authenticate(
    session: &mut SessionExt<impl AptosMoveResolver>,
    gas_meter: &mut impl GasMeter,
    account: AccountAddress,
    function_info: FunctionInfo,
    auth_data: &AbstractAuthenticationData,
    traversal_context: &mut TraversalContext,
    module_storage: &impl ModuleStorage,
) -> VMResult<Vec<u8>> {
    let auth_data = bcs::to_bytes(auth_data).expect("from rust succeeds");
    let mut params = serialize_values(&vec![
        MoveValue::Signer(account),
        function_info.as_move_value(),
    ]);
    params.push(auth_data);
    session
        .execute_function_bypass_visibility(
            &ACCOUNT_ABSTRACTION_MODULE,
            AUTHENTICATE,
            vec![],
            params,
            gas_meter,
            traversal_context,
            module_storage,
        )
        .map(|mut return_vals| {
            assert!(
                return_vals.mutable_reference_outputs.is_empty()
                    && return_vals.return_values.len() == 1,
                "Abstraction authentication function must only have 1 return value"
            );
            let (signer_data, signer_layout) = return_vals.return_values.pop().expect("Must exist");
            assert_eq!(
                signer_layout,
                MoveTypeLayout::Signer,
                "Abstraction authentication function returned non-signer."
            );
            signer_data
        })
}

/// Determines if an account should be automatically created as part of a sponsored transaction.
/// This function checks several conditions that must all be met:
///
/// 1. Feature flag check: Either DEFAULT_ACCOUNT_RESOURCE or SPONSORED_AUTOMATIC_ACCOUNT_V1_CREATION is enabled
/// 2. For SPONSORED_AUTOMATIC_ACCOUNT_V1_CREATION: Transaction has a fee payer (for sponsored transactions)
/// 3. Transaction sequence number is 0 (indicating a new account)
/// 4. Account resource does not already exist for the sender address
///
/// This is used to support automatic account creation for sponsored transactions or after enabling default account
/// resource feature, allowing new accounts to be created without requiring an explicit account creation transaction.
pub(crate) fn should_create_account_resource(
    txn_data: &TransactionMetadata,
    features: &Features,
    resolver: &impl AptosMoveResolver,
    module_storage: &impl ModuleStorage,
) -> VMResult<bool> {
    if (features.is_enabled(FeatureFlag::DEFAULT_ACCOUNT_RESOURCE)
        || (features.is_enabled(FeatureFlag::SPONSORED_AUTOMATIC_ACCOUNT_V1_CREATION)
            && txn_data.fee_payer.is_some()))
        && txn_data.replay_protector == ReplayProtector::SequenceNumber(0)
    {
        let account_tag = AccountResource::struct_tag();

        // INVARIANT:
        //   Account lives at a special address, so we should not be charging for it and unmetered
        //   access is safe. There are tests that ensure that address is always special.
        assert!(account_tag.address.is_special());
        let module = module_storage.unmetered_get_existing_deserialized_module(
            &account_tag.address,
            &account_tag.module,
        )?;

        let (maybe_bytes, _) = resolver
            .get_resource_bytes_with_metadata_and_layout(
                &txn_data.sender(),
                &account_tag,
                &module.metadata,
                None,
            )
            .map_err(|e| e.finish(Location::Undefined))?;
        return Ok(maybe_bytes.is_none());
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use crate::AptosVM;
    use aptos_types::{
        account_address::AccountAddress,
        account_config::{NEW_EPOCH_EVENT_MOVE_TYPE_TAG, NEW_EPOCH_EVENT_V2_MOVE_TYPE_TAG},
        contract_event::ContractEvent,
        event::EventKey,
    };

    #[test]
    fn vm_thread_safe() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}

        assert_send::<AptosVM>();
        assert_sync::<AptosVM>();
    }

    #[test]
    fn should_restart_execution_on_new_epoch() {
        let new_epoch_event = ContractEvent::new_v1(
            EventKey::new(0, AccountAddress::ONE),
            0,
            NEW_EPOCH_EVENT_MOVE_TYPE_TAG.clone(),
            vec![],
        )
        .unwrap();
        let new_epoch_event_v2 =
            ContractEvent::new_v2(NEW_EPOCH_EVENT_V2_MOVE_TYPE_TAG.clone(), vec![]).unwrap();
        assert!(AptosVM::should_restart_execution(&[(
            new_epoch_event,
            None
        )]));
        assert!(AptosVM::should_restart_execution(&[(
            new_epoch_event_v2,
            None
        )]));
    }
}
