// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    metrics,
    metrics::{EXECUTOR_ERRORS, OTHER_TIMERS},
    workflow::{do_collateral::DoCollateral, do_orders::DoOrders, do_positions::DoPositions},
};
use anyhow::{anyhow, ensure, Result};
use aptos_block_executor::txn_provider::default::DefaultTxnProvider;
#[cfg(feature = "consensus-only-perf-test")]
use aptos_block_executor::txn_provider::TxnProvider;
use aptos_crypto::HashValue;
use aptos_drop_helper::DEFAULT_DROPPER;
use aptos_executor_service::{
    local_executor_helper::SHARDED_BLOCK_EXECUTOR,
    remote_executor_client::{get_remote_addresses, REMOTE_SHARDED_BLOCK_EXECUTOR},
};
use aptos_executor_types::{
    execution_output::ExecutionOutput,
    planned::Planned,
    should_forward_to_subscription_service,
    transactions_with_output::{TransactionsToKeep, TransactionsWithOutput},
};
use aptos_experimental_runtimes::thread_manager::THREAD_MANAGER;
use aptos_logger::prelude::*;
use aptos_metrics_core::TimerHelper;
use aptos_storage_interface::state_store::{
    collateral::CollateralParent,
    orders::OrderParent,
    positions::PositionParent,
    state::LedgerState,
    state_update_refs::StateUpdateRefs,
    state_view::cached_state_view::{CachedStateView, PrimingPolicy},
};
#[cfg(feature = "consensus-only-perf-test")]
use aptos_types::transaction::ExecutionStatus;
use aptos_types::{
    block_executor::{
        config::BlockExecutorConfigFromOnchain,
        partitioner::{ExecutableTransactions, PartitionedTransactions},
        transaction_slice_metadata::TransactionSliceMetadata,
    },
    contract_event::ContractEvent,
    epoch_state::EpochState,
    on_chain_config::{ConfigurationResource, OnChainConfig, ValidatorSet},
    state_store::{
        state_key::StateKey, state_storage_usage::StateStorageUsage, state_value::StateValue,
        TStateView,
    },
    transaction::{
        signature_verified_transaction::SignatureVerifiedTransaction, AuxiliaryInfo,
        AuxiliaryInfoTrait, BlockOutput, CacheInvalidationInfo, PersistedAuxiliaryInfo,
        Transaction, TransactionOutput, TransactionStatus, Version,
    },
};
use aptos_vm::VMBlockExecutor;
use itertools::Itertools;
use std::sync::Arc;

pub struct DoGetExecutionOutput;

impl DoGetExecutionOutput {
    pub fn by_transaction_execution<V: VMBlockExecutor>(
        executor: &V,
        transactions: ExecutableTransactions,
        auxiliary_infos: Vec<AuxiliaryInfo>,
        parent_state: &LedgerState,
        parent_positions: Option<PositionParent<'_>>,
        parent_orders: Option<OrderParent<'_>>,
        parent_collateral: Option<CollateralParent<'_>>,
        state_view: CachedStateView,
        onchain_config: BlockExecutorConfigFromOnchain,
        transaction_slice_metadata: TransactionSliceMetadata,
    ) -> Result<ExecutionOutput> {
        let out = match transactions {
            ExecutableTransactions::Unsharded(txns) => {
                Self::by_transaction_execution_unsharded::<V>(
                    executor,
                    txns,
                    auxiliary_infos,
                    parent_state,
                    parent_positions,
                    parent_orders,
                    parent_collateral,
                    state_view,
                    onchain_config,
                    transaction_slice_metadata,
                )?
            },
            // TODO: Execution with auxiliary info is yet to be supported properly here for sharded transactions
            ExecutableTransactions::Sharded(txns) => Self::by_transaction_execution_sharded::<V>(
                txns,
                auxiliary_infos,
                parent_state,
                parent_positions,
                parent_orders,
                parent_collateral,
                state_view,
                onchain_config,
                transaction_slice_metadata.append_state_checkpoint_to_block(),
            )?,
        };

        let ret = out.clone();
        THREAD_MANAGER.get_background_pool().spawn(move || {
            let _timer = OTHER_TIMERS.timer_with(&["async_update_counters__by_execution"]);
            for x in [&out.to_commit, &out.to_retry, &out.to_discard] {
                metrics::update_counters_for_processed_chunk(
                    &x.transactions,
                    &x.transaction_outputs,
                    "execution",
                )
            }
        });

        Ok(ret)
    }

    fn by_transaction_execution_unsharded<V: VMBlockExecutor>(
        executor: &V,
        transactions: Vec<SignatureVerifiedTransaction>,
        auxiliary_infos: Vec<AuxiliaryInfo>,
        parent_state: &LedgerState,
        parent_positions: Option<PositionParent<'_>>,
        parent_orders: Option<OrderParent<'_>>,
        parent_collateral: Option<CollateralParent<'_>>,
        state_view: CachedStateView,
        onchain_config: BlockExecutorConfigFromOnchain,
        transaction_slice_metadata: TransactionSliceMetadata,
    ) -> Result<ExecutionOutput> {
        let txn_provider = DefaultTxnProvider::new(transactions, auxiliary_infos.clone());
        let block_output = Self::execute_block::<V>(
            executor,
            &txn_provider,
            &state_view,
            onchain_config,
            transaction_slice_metadata,
        )?;
        let (mut transaction_outputs, block_epilogue_txn, cache_invalidation_info) =
            block_output.into_inner();
        let (transactions, mut auxiliary_infos) = txn_provider.into_inner();
        let mut transactions = transactions
            .into_iter()
            .map(|t| t.into_inner())
            .collect_vec();
        if let Some(block_epilogue_txn) = block_epilogue_txn {
            transactions.push(block_epilogue_txn.into_inner());

            // Check if all existing auxiliary infos are None to maintain consistency
            let all_auxiliary_infos_are_none = auxiliary_infos
                .iter()
                .all(|info| matches!(info.persisted_info(), PersistedAuxiliaryInfo::None));

            let block_epilogue_aux_info = if all_auxiliary_infos_are_none {
                // If all other auxiliary infos are None, use None for consistency (version 0 behavior)
                AuxiliaryInfo::new(PersistedAuxiliaryInfo::None, None)
            } else {
                // Otherwise, use the standard function (version 1 behavior)
                AuxiliaryInfo::auxiliary_info_at_txn_index(transactions.len() as u32 - 1)
            };

            auxiliary_infos.push(block_epilogue_aux_info);
        }

        if onchain_config.hotness_in_epilogue() {
            Self::convert_write_sets_to_v1(&mut transaction_outputs);
        }

        Parser::parse()
            .first_version(state_view.next_version())
            .transactions(transactions)
            .transaction_outputs(transaction_outputs)
            .auxiliary_infos(auxiliary_infos)
            .parent_state(parent_state)
            .maybe_parent_positions(parent_positions)
            .maybe_parent_orders(parent_orders)
            .maybe_parent_collateral(parent_collateral)
            .base_state_view(state_view)
            .prime_state_cache(false)
            .maybe_cache_invalidation_info(cache_invalidation_info)
            .is_block(
                transaction_slice_metadata
                    .append_state_checkpoint_to_block()
                    .is_some(),
            )
            .transaction_info_v1(onchain_config.transaction_info_v1())
            .hot_state_root_in_txn_info(onchain_config.hot_state_root_in_txn_info())
            .compute_trading_native_state_roots(onchain_config.compute_trading_native_state_roots())
            .build()
    }

    pub fn by_transaction_execution_sharded<V: VMBlockExecutor>(
        transactions: PartitionedTransactions,
        auxiliary_infos: Vec<AuxiliaryInfo>,
        parent_state: &LedgerState,
        parent_positions: Option<PositionParent<'_>>,
        parent_orders: Option<OrderParent<'_>>,
        parent_collateral: Option<CollateralParent<'_>>,
        state_view: CachedStateView,
        onchain_config: BlockExecutorConfigFromOnchain,
        append_state_checkpoint_to_block: Option<HashValue>,
    ) -> Result<ExecutionOutput> {
        let state_view_arc = Arc::new(state_view);
        let mut transaction_outputs = Self::execute_block_sharded::<V>(
            transactions.clone(),
            state_view_arc.clone(),
            onchain_config,
        )?;
        if onchain_config.hotness_in_epilogue() {
            Self::convert_write_sets_to_v1(&mut transaction_outputs);
        }

        // TODO(Manu): Handle state checkpoint here.

        // TODO(skedia) add logic to emit counters per shard instead of doing it globally.

        // Unwrapping here is safe because the execution has finished and it is guaranteed that
        // the state view is not used anymore.
        let state_view = Arc::try_unwrap(state_view_arc).unwrap();
        Parser::parse()
            .first_version(state_view.next_version())
            .transactions(
                PartitionedTransactions::flatten(transactions)
                    .into_iter()
                    .map(|t| t.into_txn().into_inner())
                    .collect(),
            )
            .transaction_outputs(transaction_outputs)
            .auxiliary_infos(auxiliary_infos)
            .parent_state(parent_state)
            .maybe_parent_positions(parent_positions)
            .maybe_parent_orders(parent_orders)
            .maybe_parent_collateral(parent_collateral)
            .base_state_view(state_view)
            .prime_state_cache(false)
            .is_block(append_state_checkpoint_to_block.is_some())
            .transaction_info_v1(onchain_config.transaction_info_v1())
            .hot_state_root_in_txn_info(onchain_config.hot_state_root_in_txn_info())
            .compute_trading_native_state_roots(onchain_config.compute_trading_native_state_roots())
            .build()
    }

    fn convert_write_sets_to_v1(transaction_outputs: &mut [TransactionOutput]) {
        transaction_outputs
            .iter_mut()
            .for_each(TransactionOutput::convert_write_set_to_v1);
    }

    pub fn by_transaction_output(
        transactions: Vec<Transaction>,
        transaction_outputs: Vec<TransactionOutput>,
        auxiliary_infos: Vec<AuxiliaryInfo>,
        parent_state: &LedgerState,
        parent_positions: Option<PositionParent<'_>>,
        parent_orders: Option<OrderParent<'_>>,
        parent_collateral: Option<CollateralParent<'_>>,
        state_view: CachedStateView,
        onchain_config: BlockExecutorConfigFromOnchain,
    ) -> Result<ExecutionOutput> {
        let out = Parser::parse()
            .first_version(state_view.next_version())
            .transactions(transactions)
            .transaction_outputs(transaction_outputs)
            .auxiliary_infos(auxiliary_infos)
            .parent_state(parent_state)
            .maybe_parent_positions(parent_positions)
            .maybe_parent_orders(parent_orders)
            .maybe_parent_collateral(parent_collateral)
            .base_state_view(state_view)
            .prime_state_cache(true)
            .is_block(false)
            .transaction_info_v1(onchain_config.transaction_info_v1())
            .hot_state_root_in_txn_info(onchain_config.hot_state_root_in_txn_info())
            .compute_trading_native_state_roots(onchain_config.compute_trading_native_state_roots())
            .build()?;

        let ret = out.clone();
        THREAD_MANAGER.get_background_pool().spawn(move || {
            let _timer = OTHER_TIMERS.timer_with(&["async_update_counters__by_output"]);
            metrics::update_counters_for_processed_chunk(
                &out.to_commit.transactions,
                &out.to_commit.transaction_outputs,
                "output",
            )
        });

        Ok(ret)
    }

    fn execute_block_sharded<V: VMBlockExecutor>(
        partitioned_txns: PartitionedTransactions,
        state_view: Arc<CachedStateView>,
        onchain_config: BlockExecutorConfigFromOnchain,
    ) -> Result<Vec<TransactionOutput>> {
        if !get_remote_addresses().is_empty() {
            Ok(V::execute_block_sharded(
                &REMOTE_SHARDED_BLOCK_EXECUTOR.lock(),
                partitioned_txns,
                state_view,
                onchain_config,
            )?)
        } else {
            Ok(V::execute_block_sharded(
                &SHARDED_BLOCK_EXECUTOR.lock(),
                partitioned_txns,
                state_view,
                onchain_config,
            )?)
        }
    }

    /// Executes the block of [Transaction]s using the [VMBlockExecutor] and returns
    /// a vector of [TransactionOutput]s.
    #[cfg(not(feature = "consensus-only-perf-test"))]
    fn execute_block<V: VMBlockExecutor>(
        executor: &V,
        txn_provider: &DefaultTxnProvider<SignatureVerifiedTransaction, AuxiliaryInfo>,
        state_view: &CachedStateView,
        onchain_config: BlockExecutorConfigFromOnchain,
        transaction_slice_metadata: TransactionSliceMetadata,
    ) -> Result<BlockOutput<SignatureVerifiedTransaction, TransactionOutput>> {
        let _timer = OTHER_TIMERS.timer_with(&["vm_execute_block"]);
        Ok(executor.execute_block(
            txn_provider,
            state_view,
            onchain_config,
            transaction_slice_metadata,
        )?)
    }

    /// In consensus-only mode, executes the block of [Transaction]s using the
    /// [VMBlockExecutor] only if its a genesis block. In all other cases, this
    /// method returns an [TransactionOutput] with an empty [WriteSet], constant
    /// gas and a [ExecutionStatus::Success] for each of the [Transaction]s.
    #[cfg(feature = "consensus-only-perf-test")]
    fn execute_block<V: VMBlockExecutor>(
        executor: &V,
        txn_provider: &DefaultTxnProvider<SignatureVerifiedTransaction>,
        state_view: &CachedStateView,
        onchain_config: BlockExecutorConfigFromOnchain,
        transaction_slice_metadata: TransactionSliceMetadata,
    ) -> Result<BlockOutput<TransactionOutput>> {
        use aptos_types::{
            state_store::{StateViewId, TStateView},
            transaction::TransactionAuxiliaryData,
            write_set::WriteSet,
        };

        let transaction_outputs = match state_view.id() {
            // this state view ID implies a genesis block in non-test cases.
            StateViewId::Miscellaneous => executor.execute_block(
                txn_provider,
                state_view,
                onchain_config,
                transaction_slice_metadata,
            )?,
            _ => BlockOutput::new(
                (0..txn_provider.num_txns())
                    .map(|_| {
                        TransactionOutput::new(
                            WriteSet::default(),
                            Vec::new(),
                            0, // Keep gas zero to match with StateCheckpoint txn output
                            TransactionStatus::Keep(ExecutionStatus::Success),
                            TransactionAuxiliaryData::None,
                        )
                    })
                    .collect::<Vec<_>>(),
                None,
                None,
            ),
        };
        Ok(transaction_outputs)
    }
}

struct Parser;

#[bon::bon]
impl Parser {
    #[builder(finish_fn = build)]
    fn parse(
        first_version: Version,
        mut transactions: Vec<Transaction>,
        mut transaction_outputs: Vec<TransactionOutput>,
        auxiliary_infos: Vec<AuxiliaryInfo>,
        parent_state: &LedgerState,
        parent_positions: Option<PositionParent<'_>>,
        parent_orders: Option<OrderParent<'_>>,
        parent_collateral: Option<CollateralParent<'_>>,
        base_state_view: CachedStateView,
        prime_state_cache: bool,
        cache_invalidation_info: Option<CacheInvalidationInfo>,
        is_block: bool,
        transaction_info_v1: bool,
        hot_state_root_in_txn_info: bool,
        compute_trading_native_state_roots: bool,
    ) -> Result<ExecutionOutput> {
        let _timer = OTHER_TIMERS.timer_with(&["parse_raw_output"]);

        // Collect all statuses.
        let mut statuses_for_input_txns = {
            let _timer = OTHER_TIMERS.timer_with(&["parse_raw_output__all_statuses"]);
            transaction_outputs
                .iter()
                .map(|t| t.status())
                .cloned()
                .collect_vec()
        };

        let mut persisted_auxiliary_infos = auxiliary_infos
            .into_iter()
            .map(|info| info.into_persisted_info())
            .collect();

        // Isolate retries and discards.
        let (to_retry, to_discard) = Self::extract_retries_and_discards(
            &mut transactions,
            &mut transaction_outputs,
            &mut persisted_auxiliary_infos,
        );

        let mut block_end_info = None;
        if is_block {
            if let Some(Transaction::BlockEpilogue(payload)) = transactions.last() {
                block_end_info = payload.try_as_block_end_info().cloned();
                ensure!(statuses_for_input_txns.pop().is_some());
            }
        }

        // The rest is to be committed, attach block epilogue as needed and optionally get next EpochState.
        let to_commit = {
            let _timer = OTHER_TIMERS.timer_with(&["parse_raw_output__to_commit"]);
            let to_commit = TransactionsWithOutput::new(
                transactions,
                transaction_outputs,
                persisted_auxiliary_infos,
            );
            // Only whole blocks are committed.
            ensure!(
                to_commit.ends_at_block_end(),
                "Txns to commit end at version {} in the middle of a block: a {} without a new \
                epoch event. Re-execution may have diverged.",
                first_version + to_commit.len() as Version - 1,
                to_commit.last().map_or("", |(txn, _, _)| txn.type_name()),
            );
            TransactionsToKeep::index(first_version, to_commit, is_block)
        };
        let next_epoch_state = {
            let _timer = OTHER_TIMERS.timer_with(&["parse_raw_output__next_epoch_state"]);
            to_commit
                .is_reconfig()
                .then(|| Self::ensure_next_epoch_state(&to_commit, &base_state_view))
                .transpose()?
        };

        base_state_view.prime_cache(
            to_commit.state_update_refs(),
            if prime_state_cache {
                PrimingPolicy::All
            } else {
                // Most of the transaction reads should already be in the cache, but some module
                // reads in the transactions might be done via the global module cache instead of
                // cached state view, so they are not present in the cache.
                // Therfore, we must prime the cache for the keys that we are going to promote into
                // hot state, regardless of `prime_state_cache`, because the write sets have only
                // the keys, not the values.
                PrimingPolicy::MakeHotOnly
            },
        )?;

        let (result_state, hot_state_updates, cold_state_updates) = parent_state
            .update_with_memorized_reads(
                base_state_view.persisted_hot_state(),
                base_state_view.persisted_state(),
                to_commit.state_update_refs(),
                base_state_view.memorized_reads(),
            )?;
        // Dropping the read cache is slow, so leave it to the dropper threads.
        DEFAULT_DROPPER.schedule_drop(base_state_view.into_memorized_reads());
        // Beside `result_state`: same inputs, same chaining off the parent,
        // and the same split at the inner state checkpoint.
        let positions = DoPositions::run(&to_commit, first_version, parent_positions)?;
        let orders = DoOrders::run(&to_commit, first_version, parent_orders)?;
        let collateral = DoCollateral::run(&to_commit, first_version, parent_collateral)?;

        let out = ExecutionOutput::builder()
            .is_block(is_block)
            .first_version(first_version)
            .statuses_for_input_txns(statuses_for_input_txns)
            .to_commit(to_commit)
            .to_discard(to_discard)
            .to_retry(to_retry)
            .result_state(result_state)
            .maybe_positions(positions)
            .maybe_orders(orders)
            .maybe_collateral(collateral)
            .hot_state_updates(hot_state_updates)
            .cold_state_updates(cold_state_updates)
            .maybe_block_end_info(block_end_info)
            .maybe_next_epoch_state(next_epoch_state)
            .maybe_cache_invalidation_info(cache_invalidation_info)
            .subscribable_events(Planned::place_holder())
            .transaction_info_v1(transaction_info_v1)
            .hot_state_root_in_txn_info(hot_state_root_in_txn_info)
            .compute_trading_native_state_roots(compute_trading_native_state_roots)
            .build();
        let ret = out.clone();
        ret.subscribable_events
            .plan(THREAD_MANAGER.get_non_exe_cpu_pool(), move || {
                Self::get_subscribable_events(&out)
            });
        Ok(ret)
    }

    fn get_subscribable_events(out: &ExecutionOutput) -> Vec<ContractEvent> {
        out.to_commit
            .transaction_outputs
            .iter()
            .flat_map(TransactionOutput::events)
            .filter(|e| should_forward_to_subscription_service(e))
            .cloned()
            .collect_vec()
    }

    fn extract_retries_and_discards(
        transactions: &mut Vec<Transaction>,
        transaction_outputs: &mut Vec<TransactionOutput>,
        persisted_auxiliary_infos: &mut Vec<PersistedAuxiliaryInfo>,
    ) -> (TransactionsWithOutput, TransactionsWithOutput) {
        let _timer = OTHER_TIMERS.timer_with(&["parse_raw_output__retries_and_discards"]);

        let mut to_discard = TransactionsWithOutput::new_empty();
        let mut to_retry = TransactionsWithOutput::new_empty();

        let mut num_keep_txns = 0;

        for idx in 0..transactions.len() {
            match transaction_outputs[idx].status() {
                TransactionStatus::Keep(_) => {
                    if num_keep_txns != idx {
                        transactions[num_keep_txns] = transactions[idx].clone();
                        transaction_outputs[num_keep_txns] = transaction_outputs[idx].clone();
                        persisted_auxiliary_infos[num_keep_txns] = persisted_auxiliary_infos[idx];
                    }
                    num_keep_txns += 1;
                },
                TransactionStatus::Retry => to_retry.push(
                    transactions[idx].clone(),
                    transaction_outputs[idx].clone(),
                    persisted_auxiliary_infos[idx],
                ),
                TransactionStatus::Discard(_) => to_discard.push(
                    transactions[idx].clone(),
                    transaction_outputs[idx].clone(),
                    persisted_auxiliary_infos[idx],
                ),
            }
        }

        transactions.truncate(num_keep_txns);
        transaction_outputs.truncate(num_keep_txns);
        persisted_auxiliary_infos.truncate(num_keep_txns);

        // Sanity check transactions with the Discard status:
        to_discard.iter().for_each(|(t, o, _)| {
            // In case a new status other than Retry, Keep and Discard is added:
            if !matches!(o.status(), TransactionStatus::Discard(_)) {
                error!("Status other than Retry, Keep or Discard; Transaction discarded.");
            }
            // VM shouldn't have output anything for discarded transactions, log if it did.
            if !o.write_set().is_empty() || !o.events().is_empty() {
                error!(
                    "Discarded transaction has non-empty write set or events. \
                        Transaction: {:?}. Status: {:?}.",
                    t,
                    o.status(),
                );
                EXECUTOR_ERRORS.inc();
            }
        });

        (to_retry, to_discard)
    }

    fn ensure_next_epoch_state(
        to_commit: &TransactionsToKeep,
        base_state_view: &CachedStateView,
    ) -> Result<EpochState> {
        // The epoch must be bumped by the last transaction, which ends the epoch.
        let last_write_set = to_commit
            .transaction_outputs
            .last()
            .ok_or_else(|| anyhow!("to_commit is empty."))?
            .write_set();
        let configuration_key = StateKey::on_chain_config::<ConfigurationResource>()?;
        ensure!(
            last_write_set.get_write_op(&configuration_key).is_some(),
            "Configuration resource not written by the last transaction on epoch change"
        );

        let write_set_view = WriteSetStateView {
            updates: to_commit.state_update_refs(),
            base_state_view,
        };

        let validator_set = ValidatorSet::fetch_config(&write_set_view)?
            .ok_or_else(|| anyhow!("ValidatorSet not found in state at the end of the block"))?;
        let configuration =
            ConfigurationResource::fetch_config(&write_set_view)?.ok_or_else(|| {
                anyhow!("Configuration resource not found in state at the end of the block")
            })?;

        Ok(EpochState::new(
            configuration.epoch(),
            (&validator_set).into(),
        ))
    }
}

/// The state at the end of the committed transactions: the latest update to a key across all of
/// them, falling back to the parent state for keys none of them updated. A VM need not emit a
/// write for a value it left unchanged (e.g. an unchanged `ValidatorSet` on epoch change), so
/// looking only at the last transaction's write set is not enough.
struct WriteSetStateView<'a> {
    updates: &'a StateUpdateRefs<'a>,
    base_state_view: &'a CachedStateView,
}

impl TStateView for WriteSetStateView<'_> {
    type Key = StateKey;

    fn get_state_value(
        &self,
        state_key: &Self::Key,
    ) -> aptos_types::state_store::StateViewResult<Option<StateValue>> {
        // `None` for no update or a hotness-only update, which leaves the value unchanged.
        match self
            .updates
            .latest_update(state_key)
            .and_then(|update| update.state_op.as_state_value_opt())
        {
            Some(value) => Ok(value.cloned()),
            None => self.base_state_view.get_state_value(state_key),
        }
    }

    fn get_usage(&self) -> aptos_types::state_store::StateViewResult<StateStorageUsage> {
        unreachable!("Not supposed to be called on WriteSetStateView.")
    }

    fn next_version(&self) -> Version {
        unreachable!("Not supposed to be called on WriteSetStateView.")
    }
}

#[cfg(test)]
mod tests {
    use super::Parser;
    use aptos_config::config::HotStateConfig;
    use aptos_storage_interface::state_store::{
        state::LedgerState, state_view::cached_state_view::CachedStateView,
    };
    use aptos_types::{
        contract_event::ContractEvent,
        transaction::{
            AuxiliaryInfo, ExecutionStatus, PersistedAuxiliaryInfo, Transaction,
            TransactionAuxiliaryData, TransactionOutput, TransactionStatus,
        },
        vm_status::StatusCode,
        write_set::WriteSet,
    };

    #[test]
    fn should_filter_subscribable_events() {
        let event_0 =
            ContractEvent::new_v2_with_type_tag_str("0x1::dkg::DKGStartEvent", b"dkg_1".to_vec());
        let event_1 = ContractEvent::new_v2_with_type_tag_str(
            "0x2345::random_module::RandomEvent",
            b"random_x".to_vec(),
        );
        let event_2 =
            ContractEvent::new_v2_with_type_tag_str("0x1::dkg::DKGStartEvent", b"dkg_2".to_vec());

        let txns = vec![Transaction::dummy(), Transaction::dummy()];
        let txn_outs = vec![
            TransactionOutput::new(
                WriteSet::default(),
                vec![event_0.clone()],
                0,
                TransactionStatus::Keep(ExecutionStatus::Success),
                TransactionAuxiliaryData::default(),
            ),
            TransactionOutput::new(
                WriteSet::default(),
                vec![event_1.clone(), event_2.clone()],
                0,
                TransactionStatus::Keep(ExecutionStatus::Success),
                TransactionAuxiliaryData::default(),
            ),
        ];
        let auxiliary_infos = vec![
            AuxiliaryInfo::new(
                PersistedAuxiliaryInfo::V1 {
                    transaction_index: 0,
                },
                None,
            ),
            AuxiliaryInfo::new(
                PersistedAuxiliaryInfo::V1 {
                    transaction_index: 1,
                },
                None,
            ),
        ];
        let state = LedgerState::new_empty(HotStateConfig::default());
        let execution_output = Parser::parse()
            .first_version(0)
            .transactions(txns)
            .transaction_outputs(txn_outs)
            .auxiliary_infos(auxiliary_infos)
            .parent_state(&state)
            .base_state_view(CachedStateView::new_dummy(&state))
            .prime_state_cache(false)
            .is_block(false)
            .transaction_info_v1(false)
            .hot_state_root_in_txn_info(false)
            .compute_trading_native_state_roots(false)
            .build()
            .unwrap();
        assert_eq!(
            vec![event_0, event_2],
            *execution_output.subscribable_events
        );
    }

    #[test]
    fn test_extract_retry_and_discard_no_reconfig() {
        let mut txns = vec![
            Transaction::dummy(),
            Transaction::dummy(),
            Transaction::dummy(),
            Transaction::dummy(),
        ];
        let mut txn_outs = vec![
            TransactionOutput::new(
                WriteSet::default(),
                vec![],
                0,
                TransactionStatus::Keep(ExecutionStatus::Success),
                TransactionAuxiliaryData::default(),
            ),
            TransactionOutput::new(
                WriteSet::default(),
                vec![],
                0,
                TransactionStatus::Discard(StatusCode::SEQUENCE_NUMBER_TOO_OLD),
                TransactionAuxiliaryData::default(),
            ),
            TransactionOutput::new(
                WriteSet::default(),
                vec![],
                0,
                TransactionStatus::Retry,
                TransactionAuxiliaryData::default(),
            ),
            TransactionOutput::new(
                WriteSet::default(),
                vec![],
                0,
                TransactionStatus::Keep(ExecutionStatus::Success),
                TransactionAuxiliaryData::default(),
            ),
        ];
        let mut auxiliary_infos = vec![
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 0,
            },
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 1,
            },
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 2,
            },
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 3,
            },
        ];
        let (to_retry, to_discard) =
            Parser::extract_retries_and_discards(&mut txns, &mut txn_outs, &mut auxiliary_infos);
        assert_eq!(to_retry.len(), 1);
        assert_eq!(to_discard.len(), 1);
        assert_eq!(txns.len(), 2);
        assert_eq!(txn_outs.len(), 2);
        assert_eq!(auxiliary_infos.len(), 2);
        assert_eq!(
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 0
            },
            auxiliary_infos[0]
        );
        assert_eq!(
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 3
            },
            auxiliary_infos[1]
        );
    }

    #[test]
    fn test_extract_retry_and_discard_reconfig() {
        let mut txns = vec![
            Transaction::dummy(),
            Transaction::dummy(),
            Transaction::dummy(),
        ];
        let mut txn_outs = vec![
            TransactionOutput::new(
                WriteSet::default(),
                vec![],
                0,
                TransactionStatus::Keep(ExecutionStatus::Success),
                TransactionAuxiliaryData::default(),
            ),
            TransactionOutput::new(
                WriteSet::default(),
                vec![],
                0,
                TransactionStatus::Retry,
                TransactionAuxiliaryData::default(),
            ),
            TransactionOutput::new(
                WriteSet::default(),
                vec![],
                0,
                TransactionStatus::Retry,
                TransactionAuxiliaryData::default(),
            ),
        ];
        let mut auxiliary_infos = vec![
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 0,
            },
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 1,
            },
            PersistedAuxiliaryInfo::V1 {
                transaction_index: 2,
            },
        ];
        let (to_retry, to_discard) =
            Parser::extract_retries_and_discards(&mut txns, &mut txn_outs, &mut auxiliary_infos);
        assert_eq!(to_retry.len(), 2);
        assert_eq!(to_discard.len(), 0);
        assert_eq!(txns.len(), 1);
        assert_eq!(txn_outs.len(), 1);
        assert_eq!(auxiliary_infos.len(), 1);
    }
}
