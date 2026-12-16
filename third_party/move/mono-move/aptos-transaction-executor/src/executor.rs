// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    errors::{DiscardReason, NoEffectsReason},
    outcome::TxnOutcome,
};
use aptos_types::{
    state_store::state_storage_usage::StateStorageUsage,
    transaction::{AuxiliaryInfo, Transaction},
};
use aptos_vm_environment::environment::AptosEnvironment;
use mono_move_core::{
    storage::{module_provider::ModuleProvider, resource_provider::ResourceProvider},
    FrameworkSymbols, InterruptSource, SlotMetadataContext,
};
use mono_move_global_context::ExecutionGuard;
use mono_move_runtime::ProductionNativeRegistry;

/// The Aptos transaction executor on MonoMove (the legacy AptosVM's role).
///
/// It is designed to be a transient object borrowing various contexts from the block coordinator,
/// for transaction execution (most likely just a single one). The execution
/// entry points live with their transaction kinds: `user_txn` and
/// `system_txns`.
pub struct AptosTransactionExecutor<'a> {
    pub(crate) guard: &'a ExecutionGuard<'a>,
    /// The framework symbols interned once into `guard`'s context.
    pub(crate) symbols: &'a FrameworkSymbols,
    /// All native functions available for this executor.
    pub(crate) natives: &'a ProductionNativeRegistry,
    pub(crate) module_provider: &'a dyn ModuleProvider,
    pub(crate) data_provider: &'a dyn ResourceProvider,
    /// Polled during a user transaction to stop it early. System transactions
    /// never poll: Block-STM runs the block epilogue after it halts the block,
    /// when every poll would ask to stop.
    pub(crate) interrupts: &'a dyn InterruptSource,
    /// The on-chain configs (features, gas schedule) at the current state.
    //
    // TODO(cleanup): reusing the legacy VM's environment type is transitional;
    // revisit once the executor grows its own config surface.
    pub(crate) env: &'a AptosEnvironment,
    /// State storage usage at the current epoch's beginning.
    pub(crate) usage: StateStorageUsage,
    /// If set, the payload runs unmetered and the epilogue charges a zero
    /// fee.
    pub(crate) unmetered: bool,
    /// Deposit prices for the storage slots user transactions write.
    pub(crate) storage_prices: SlotMetadataContext,
}

impl<'a> AptosTransactionExecutor<'a> {
    /// Constructs a new `AptosTransactionExecutor`. The borrowed contexts are
    /// built and owned by the block coordinator, which reuses them across the
    /// executors it creates.
    pub fn new(
        guard: &'a ExecutionGuard<'a>,
        natives: &'a ProductionNativeRegistry,
        module_provider: &'a dyn ModuleProvider,
        data_provider: &'a dyn ResourceProvider,
        interrupts: &'a dyn InterruptSource,
        env: &'a AptosEnvironment,
        usage: StateStorageUsage,
    ) -> Self {
        Self {
            guard,
            symbols: guard.framework_symbols(),
            natives,
            module_provider,
            data_provider,
            interrupts,
            env,
            usage,
            unmetered: false,
            storage_prices: SlotMetadataContext::default(),
        }
    }

    /// Runs the payload unmetered, making the epilogue charge a zero fee.
    /// For replay- and simulation-style callers that need gas-independent
    /// outputs.
    pub fn without_metering(mut self) -> Self {
        self.unmetered = true;
        self
    }

    /// Sets the deposit prices for the storage slots user transactions write.
    pub fn with_storage_prices(mut self, storage_prices: SlotMetadataContext) -> Self {
        self.storage_prices = storage_prices;
        self
    }

    /// Executes any transaction, dispatching to its kind's entry point.
    //
    // TODO(completeness): genesis and validator transactions; some may stay
    // the block coordinator's job.
    pub fn execute_transaction(&self, txn: &Transaction, aux_info: &AuxiliaryInfo) -> TxnOutcome {
        match txn {
            Transaction::UserTransaction(txn) => self.execute_user_transaction(txn, aux_info),
            Transaction::BlockMetadata(block_metadata) => {
                self.execute_block_metadata_transaction(block_metadata, aux_info)
            },
            Transaction::BlockMetadataExt(block_metadata_ext) => {
                self.execute_block_metadata_ext_transaction(block_metadata_ext, aux_info)
            },
            Transaction::BlockEpilogue(block_epilogue) => {
                self.execute_block_epilogue_transaction(block_epilogue)
            },
            Transaction::GenesisTransaction(_) => TxnOutcome::Discarded {
                reason: DiscardReason::Unsupported("genesis transactions"),
                effects: None,
            },
            // A state checkpoint runs nothing on-chain; it only marks a point
            // for the executor to checkpoint the state tree at.
            Transaction::StateCheckpoint(_) => {
                TxnOutcome::ExecutedNoEffects(NoEffectsReason::NothingToExecute)
            },
            Transaction::ValidatorTransaction(_) => TxnOutcome::Discarded {
                reason: DiscardReason::Unsupported("validator transactions"),
                effects: None,
            },
        }
    }
}
