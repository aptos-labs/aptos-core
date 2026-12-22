// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    block_preparer::BlockPreparer,
    consensus_observer::publisher::consensus_publisher::ConsensusPublisher, error::StateSyncError,
    monitor, network::NetworkSender, payload_manager::TPayloadManager,
    pipeline::pipeline_builder::PipelineBuilder, state_replication::StateComputer,
    transaction_deduper::TransactionDeduper, transaction_shuffler::TransactionShuffler,
    txn_notifier::TxnNotifier,
};
use anyhow::Result;
use aptos_config::config::BlockTransactionFilterConfig;
use aptos_consensus_notifications::ConsensusNotificationSender;
use aptos_consensus_types::common::Round;
use aptos_executor_types::BlockExecutorTrait;
use aptos_infallible::RwLock;
use aptos_logger::prelude::*;
use aptos_types::{
    account_address::AccountAddress, block_executor::config::BlockExecutorConfigFromOnchain,
    epoch_state::EpochState, ledger_info::LedgerInfoWithSignatures,
    on_chain_config::OnChainConsensusConfig, secret_sharing::SecretShareConfig,
    validator_signer::ValidatorSigner,
};
use fail::fail_point;
use std::{boxed::Box, sync::Arc, time::Duration};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Copy, Debug, Eq, PartialEq, PartialOrd, Ord, Hash)]
struct LogicalTime {
    epoch: u64,
    round: Round,
}

impl LogicalTime {
    pub fn new(epoch: u64, round: Round) -> Self {
        Self { epoch, round }
    }
}

#[derive(Clone)]
struct MutableState {
    validators: Arc<[AccountAddress]>,
    payload_manager: Arc<dyn TPayloadManager>,
    transaction_shuffler: Arc<dyn TransactionShuffler>,
    block_executor_onchain_config: BlockExecutorConfigFromOnchain,
    transaction_deduper: Arc<dyn TransactionDeduper>,
    is_randomness_enabled: bool,
    is_decryption_enabled: bool,
    consensus_onchain_config: OnChainConsensusConfig,
    persisted_auxiliary_info_version: u8,
    network_sender: Arc<NetworkSender>,
    secret_share_config: Option<SecretShareConfig>,
    consensus_publisher: Option<Arc<ConsensusPublisher>>,
    enable_v2_observer_messages: bool,
}

/// Basic communication with the Execution module;
/// implements StateComputer traits.
pub struct ExecutionProxy {
    executor: Arc<dyn BlockExecutorTrait>,
    txn_notifier: Arc<dyn TxnNotifier>,
    state_sync_notifier: Arc<dyn ConsensusNotificationSender>,
    write_mutex: AsyncMutex<LogicalTime>,
    txn_filter_config: Arc<BlockTransactionFilterConfig>,
    state: RwLock<Option<MutableState>>,
    enable_pre_commit: bool,
}

impl ExecutionProxy {
    pub fn new(
        executor: Arc<dyn BlockExecutorTrait>,
        txn_notifier: Arc<dyn TxnNotifier>,
        state_sync_notifier: Arc<dyn ConsensusNotificationSender>,
        txn_filter_config: BlockTransactionFilterConfig,
        enable_pre_commit: bool,
    ) -> Self {
        Self {
            executor,
            txn_notifier,
            state_sync_notifier,
            write_mutex: AsyncMutex::new(LogicalTime::new(0, 0)),
            txn_filter_config: Arc::new(txn_filter_config),
            state: RwLock::new(None),
            enable_pre_commit,
        }
    }

    pub fn pipeline_builder(&self, commit_signer: Arc<ValidatorSigner>) -> PipelineBuilder {
        let MutableState {
            validators,
            payload_manager,
            transaction_shuffler,
            block_executor_onchain_config,
            transaction_deduper,
            is_randomness_enabled,
            is_decryption_enabled,
            consensus_onchain_config,
            persisted_auxiliary_info_version,
            network_sender,
            secret_share_config,
            consensus_publisher,
            enable_v2_observer_messages,
        } = self
            .state
            .read()
            .as_ref()
            .cloned()
            .expect("must be set within an epoch");

        let block_preparer = Arc::new(BlockPreparer::new(
            payload_manager.clone(),
            self.txn_filter_config.clone(),
            transaction_deduper.clone(),
            transaction_shuffler.clone(),
        ));
        PipelineBuilder::new(
            block_preparer,
            self.executor.clone(),
            validators,
            block_executor_onchain_config,
            is_randomness_enabled,
            is_decryption_enabled,
            commit_signer,
            self.state_sync_notifier.clone(),
            payload_manager,
            self.txn_notifier.clone(),
            self.enable_pre_commit,
            &consensus_onchain_config,
            persisted_auxiliary_info_version,
            network_sender,
            secret_share_config,
            consensus_publisher,
            enable_v2_observer_messages,
        )
    }
}

#[async_trait::async_trait]
impl StateComputer for ExecutionProxy {
    /// Best effort state synchronization for the specified duration
    async fn sync_for_duration(
        &self,
        duration: Duration,
    ) -> Result<LedgerInfoWithSignatures, StateSyncError> {
        // Grab the logical time lock
        let mut latest_logical_time = self.write_mutex.lock().await;

        // Before state synchronization, we have to call finish() to free the
        // in-memory SMT held by the BlockExecutor to prevent a memory leak.
        self.executor.finish();

        // Inject an error for fail point testing
        fail_point!("consensus::sync_for_duration", |_| {
            Err(anyhow::anyhow!("Injected error in sync_for_duration").into())
        });

        // Invoke state sync to synchronize for the specified duration. Here, the
        // ChunkExecutor will process chunks and commit to storage. However, after
        // block execution and commits, the internal state of the ChunkExecutor may
        // not be up to date. So, it is required to reset the cache of the
        // ChunkExecutor in state sync when requested to sync.
        let result = monitor!(
            "sync_for_duration",
            self.state_sync_notifier.sync_for_duration(duration).await
        );

        // Update the latest logical time
        if let Ok(latest_synced_ledger_info) = &result {
            let ledger_info = latest_synced_ledger_info.ledger_info();
            let synced_logical_time = LogicalTime::new(ledger_info.epoch(), ledger_info.round());
            *latest_logical_time = synced_logical_time;
        }

        // Similarly, after state synchronization, we have to reset the cache of
        // the BlockExecutor to guarantee the latest committed state is up to date.
        self.executor.reset()?;

        // Return the result
        result.map_err(|error| {
            let anyhow_error: anyhow::Error = error.into();
            anyhow_error.into()
        })
    }

    /// Synchronize to a commit that is not present locally.
    async fn sync_to_target(&self, target: LedgerInfoWithSignatures) -> Result<(), StateSyncError> {
        // Grab the logical time lock and calculate the target logical time
        let mut latest_logical_time = self.write_mutex.lock().await;
        let target_logical_time =
            LogicalTime::new(target.ledger_info().epoch(), target.ledger_info().round());

        // The pipeline phase already committed beyond the target block timestamp, just return.
        if *latest_logical_time >= target_logical_time {
            warn!(
                "State sync target {:?} is lower than already committed logical time {:?}",
                target_logical_time, *latest_logical_time
            );
            return Ok(());
        }

        // Before state synchronization, we have to call finish() to free the
        // in-memory SMT held by BlockExecutor to prevent a memory leak.
        self.executor.finish();

        // This is to update QuorumStore with the latest known commit in the system,
        // so it can set batches expiration accordingly.
        // Might be none if called in the recovery path, or between epoch stop and start.
        if let Some(inner) = self.state.read().as_ref() {
            let block_timestamp = target.commit_info().timestamp_usecs();
            inner
                .payload_manager
                .notify_commit(block_timestamp, Vec::new());
        }

        // Inject an error for fail point testing
        fail_point!("consensus::sync_to_target", |_| {
            Err(anyhow::anyhow!("Injected error in sync_to_target").into())
        });

        // Invoke state sync to synchronize to the specified target. Here, the
        // ChunkExecutor will process chunks and commit to storage. However, after
        // block execution and commits, the internal state of the ChunkExecutor may
        // not be up to date. So, it is required to reset the cache of the
        // ChunkExecutor in state sync when requested to sync.
        let result = monitor!(
            "sync_to_target",
            self.state_sync_notifier.sync_to_target(target).await
        );

        // Similarly, after state synchronization, we have to reset the cache of
        // the BlockExecutor to guarantee the latest committed state is up to date.
        self.executor.reset()?;

        // A failed attempt must not make the same target look committed
        // on retry. Publish progress only after both sync and reset succeed.
        if result.is_ok() {
            *latest_logical_time = target_logical_time;
        }
        result.map_err(|error| {
            let anyhow_error: anyhow::Error = error.into();
            anyhow_error.into()
        })
    }

    fn new_epoch(
        &self,
        epoch_state: &EpochState,
        payload_manager: Arc<dyn TPayloadManager>,
        transaction_shuffler: Arc<dyn TransactionShuffler>,
        block_executor_onchain_config: BlockExecutorConfigFromOnchain,
        transaction_deduper: Arc<dyn TransactionDeduper>,
        randomness_enabled: bool,
        decryption_enabled: bool,
        consensus_onchain_config: OnChainConsensusConfig,
        persisted_auxiliary_info_version: u8,
        network_sender: Arc<NetworkSender>,
        secret_share_config: Option<SecretShareConfig>,
        consensus_publisher: Option<Arc<ConsensusPublisher>>,
        enable_v2_observer_messages: bool,
    ) {
        *self.state.write() = Some(MutableState {
            validators: epoch_state
                .verifier
                .get_ordered_account_addresses_iter()
                .collect::<Vec<_>>()
                .into(),
            payload_manager,
            transaction_shuffler,
            block_executor_onchain_config,
            transaction_deduper,
            is_randomness_enabled: randomness_enabled,
            is_decryption_enabled: decryption_enabled,
            consensus_onchain_config,
            persisted_auxiliary_info_version,
            network_sender,
            secret_share_config,
            consensus_publisher,
            enable_v2_observer_messages,
        });
    }

    // Clears the epoch-specific state. Only a sync_to call is expected before calling new_epoch
    // on the next epoch.
    fn end_epoch(&self) {
        self.state.write().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::txn_notifier::MempoolNotifier;
    use aptos_consensus_notifications::{
        new_consensus_notifier_listener_pair, ConsensusNotification, Error,
    };
    use aptos_crypto::HashValue;
    use aptos_executor_types::{state_compute_result::StateComputeResult, ExecutorResult};
    use aptos_storage_interface::state_store::state_view::cached_state_view::CachedStateView;
    use aptos_types::{
        aggregate_signature::AggregateSignature, block_executor::partitioner::ExecutableBlock,
        block_info::BlockInfo, ledger_info::LedgerInfo,
    };
    use futures::StreamExt;

    mockall::mock! {
        Executor {}
        impl BlockExecutorTrait for Executor {
            fn committed_block_id(&self) -> HashValue;
            fn reset(&self) -> Result<()>;
            fn finish(&self);
            fn execute_and_update_state(&self, block: ExecutableBlock, parent: HashValue,
                config: BlockExecutorConfigFromOnchain) -> ExecutorResult<()>;
            fn ledger_update(&self, id: HashValue, parent: HashValue) -> ExecutorResult<StateComputeResult>;
            fn pre_commit_block(&self, id: HashValue) -> ExecutorResult<()>;
            fn commit_ledger(&self, proof: LedgerInfoWithSignatures) -> ExecutorResult<()>;
            fn state_view(&self, id: HashValue) -> ExecutorResult<CachedStateView>;
        }
    }

    #[tokio::test]
    async fn retry_same_target_after_notification_and_reset_errors() {
        let mut executor = MockExecutor::new();
        executor.expect_finish().times(3).return_const(());
        executor.expect_reset().once().returning(|| Ok(()));
        executor
            .expect_reset()
            .once()
            .returning(|| anyhow::bail!("reset failed"));
        executor.expect_reset().once().returning(|| Ok(()));

        let (sender, mut listener) = new_consensus_notifier_listener_pair(1_000);
        let proxy = ExecutionProxy::new(
            Arc::new(executor),
            Arc::new(MempoolNotifier::new(
                futures::channel::mpsc::channel(1).0,
                1_000,
            )),
            Arc::new(sender),
            BlockTransactionFilterConfig::default(),
            true,
        );
        let target = LedgerInfoWithSignatures::new(
            LedgerInfo::new(
                BlockInfo::new(
                    1,
                    42,
                    HashValue::random(),
                    HashValue::random(),
                    100,
                    1,
                    None,
                ),
                HashValue::zero(),
            ),
            AggregateSignature::empty(),
        );
        for attempt in 0..3 {
            let reply = async {
                let Some(ConsensusNotification::SyncToTarget(request)) = listener.next().await
                else {
                    panic!("expected state sync request");
                };
                assert_eq!(request.get_target(), &target);
                let result = if attempt == 0 {
                    Err(Error::UnexpectedErrorEncountered("sync failed".into()))
                } else {
                    Ok(())
                };
                listener
                    .respond_to_sync_target_notification(request, result)
                    .unwrap();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(proxy.sync_to_target(target.clone()), reply)
            })
            .await
            .expect("same target must be sent again until sync and reset succeed");
            assert_eq!(result.is_ok(), attempt == 2);
            let expected = if attempt == 2 {
                LogicalTime::new(1, 42)
            } else {
                LogicalTime::new(0, 0)
            };
            assert_eq!(*proxy.write_mutex.lock().await, expected);
        }
        // A completed target must leave the active executor untouched.
        tokio::time::timeout(Duration::from_secs(5), proxy.sync_to_target(target))
            .await
            .unwrap()
            .unwrap();
    }
}
