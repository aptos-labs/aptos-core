// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#![allow(unexpected_cfgs)]

use super::DEFEAULT_MAX_BATCH_TXNS;
use crate::config::{
    config_optimizer::ConfigOptimizer, config_sanitizer::ConfigSanitizer,
    node_config_loader::NodeType, Error, NodeConfig, QuorumStoreConfig, ReliableBroadcastConfig,
    SafetyRulesConfig, BATCH_PADDING_BYTES,
};
use aptos_crypto::_once_cell::sync::Lazy;
use aptos_types::chain_id::ChainId;
use cfg_if::cfg_if;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;
use std::path::PathBuf;

// NOTE: when changing, make sure to update QuorumStoreBackPressureConfig::backlog_txn_limit_count as well.
pub const MAX_SENDING_BLOCK_TXNS_AFTER_FILTERING: u64 = 1800;
const MAX_SENDING_OPT_BLOCK_TXNS_AFTER_FILTERING: u64 = 1300;
const MAX_SENDING_BLOCK_TXNS: u64 = 5000;
pub(crate) static MAX_RECEIVING_BLOCK_TXNS: Lazy<u64> =
    Lazy::new(|| 10000.max(2 * MAX_SENDING_BLOCK_TXNS));
// stop reducing size at this point, so 1MB transactions can still go through
const MIN_BLOCK_BYTES_OVERRIDE: u64 = 1024 * 1024 + BATCH_PADDING_BYTES as u64;
// We should reduce block size only until two QS batch sizes.
const MIN_BLOCK_TXNS_AFTER_FILTERING: u64 = DEFEAULT_MAX_BATCH_TXNS as u64 * 2;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ConsensusConfig {
    // length of inbound queue of messages
    pub max_network_channel_size: usize,
    pub max_sending_block_txns: u64,
    pub max_sending_block_txns_after_filtering: u64,
    pub max_sending_opt_block_txns_after_filtering: u64,
    pub max_sending_block_bytes: u64,
    pub max_sending_inline_txns: u64,
    pub max_sending_inline_bytes: u64,
    pub max_receiving_block_txns: u64,
    pub max_receiving_block_bytes: u64,
    pub max_pruned_blocks_in_mem: usize,
    // Timeout for consensus to get an ack from mempool for executed transactions (in milliseconds)
    pub mempool_executed_txn_timeout_ms: u64,
    // Timeout for consensus to pull transactions from mempool and get a response (in milliseconds)
    pub mempool_txn_pull_timeout_ms: u64,
    pub round_initial_timeout_ms: u64,
    pub round_timeout_backoff_exponent_base: f64,
    pub round_timeout_backoff_max_exponent: usize,
    pub safety_rules: SafetyRulesConfig,
    // Only sync committed transactions but not vote for any pending blocks. This is useful when
    // validators coordinate on the latest version to apply a manual transaction.
    pub sync_only: bool,
    // The size of the round/recovery manager and proposal buffer channels.
    pub internal_per_key_channel_size: usize,
    pub quorum_store_pull_timeout_ms: u64,
    // Decides how long the leader waits before proposing empty block if there's no txns in mempool
    pub quorum_store_poll_time_ms: u64,
    // Whether to create partial blocks when few transactions exist, or empty blocks when there is
    // pending ordering, or to wait for quorum_store_poll_count * 30ms to collect transactions for a block
    //
    // It is more efficient to execute larger blocks, as it creates less overhead. On the other hand
    // waiting increases latency (unless we are under high load that added waiting latency
    // is compensated by faster execution time). So we want to balance the two, by waiting only
    // when we are saturating the execution pipeline:
    // - if there are more pending blocks then usual in the execution pipeline,
    //   block is going to wait there anyways, so we can wait to create a bigger/more efificent block
    // - in case our node is faster than others, and we don't have many pending blocks,
    //   but we still see very large recent (pending) blocks, we know that there is demand
    //   and others are creating large blocks, so we can wait as well.
    pub wait_for_full_blocks_above_pending_blocks: usize,
    pub wait_for_full_blocks_above_recent_fill_threshold: f32,
    pub intra_consensus_channel_buffer_size: usize,
    pub quorum_store: QuorumStoreConfig,
    pub vote_back_pressure_limit: u64,
    /// Maximum gap between commit round and current commit root before triggering state sync.
    /// Must be larger than buffer manager MAX_BACKLOG (20). Defaults to 60.
    pub max_commit_gap: u64,
    /// If set, skip state sync when the block is not in the tree but the round gap
    /// is within this threshold. The block is likely in-flight from an optimistic proposal.
    /// Defaults to Some(20). Set to None to disable.
    pub skip_sync_small_gap_rounds: Option<u64>,
    /// If backpressure target block size is below it, update `max_txns_to_execute` instead.
    /// Applied to execution, pipeline and chain health backpressure.
    /// Needed as we cannot subsplit QS batches.
    pub min_max_txns_in_block_after_filtering_from_backpressure: u64,
    pub execution_backpressure: Option<ExecutionBackpressureConfig>,
    pub pipeline_backpressure: Vec<PipelineBackpressureValues>,
    // Used to decide if backoff is needed.
    // must match one of the CHAIN_HEALTH_WINDOW_SIZES values.
    pub window_for_chain_health: usize,
    pub chain_health_backoff: Vec<ChainHealthBackoffValues>,
    // Deprecated
    pub qc_aggregator_type: QcAggregatorType,
    // Max blocks allowed for block retrieval requests
    pub max_blocks_per_sending_request: u64,
    pub max_blocks_per_sending_request_quorum_store_override: u64,
    pub max_blocks_per_receiving_request: u64,
    pub max_blocks_per_receiving_request_quorum_store_override: u64,
    pub broadcast_vote: bool,
    /// Broadcast votes without the sender's SyncInfo and order votes without the QC. Only
    /// applies when `broadcast_vote` is set. Receivers accept both forms either way.
    pub slim_vote_msgs: bool,
    /// EXPERIMENT ONLY. Broadcast optimistic proposals without the proposer's SyncInfo. A
    /// receiver that is behind asks the proposer for it. Receivers accept both forms either
    /// way. The message format differs from the one on mainnet.
    pub slim_opt_proposal_msgs: bool,
    /// EXPERIMENT ONLY. Broadcast regular proposals without the proposer's SyncInfo. A
    /// proposal whose block extends the QC of the previous round carries nothing else. A
    /// proposal after a timeout carries only the timeout certificate. The message format
    /// differs from the one on mainnet.
    pub slim_proposal_msgs: bool,
    /// EXPERIMENT ONLY. Broadcast every timeout message without the highest QC and without
    /// the SyncInfo, also when a round stays stuck. A receiver without the QC asks the
    /// sender for its SyncInfo. Receivers accept both forms either way.
    pub slim_round_timeout_msgs: bool,
    /// Experimental future-round window for slim votes and timeouts in failpoints builds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slim_future_vote_rounds: Option<u64>,
    /// EXPERIMENT ONLY. Interval of post-quantum (SLH-DSA) checkpoints of committed
    /// blocks, in milliseconds. 0 turns checkpoints off.
    pub pq_checkpoint_interval_ms: u64,
    /// Forge-only Simple-IT ordering. None runs the normal round manager.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simple_it_checkpoint_blocks: Option<u64>,
    /// Match the Simple-IT V2 proven-batch pull path in Forge controls.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub simple_it_proven_batches: bool,
    /// Pinned per-epoch checkpoint and message keys and independent safety volume.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simple_it_key_dir: Option<PathBuf>,
    /// From this epoch onward every pinned key manifest must match governance.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simple_it_registry_activation_epoch: Option<u64>,
    /// Optional committed history horizon for pinned replicas. Keep archival peers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simple_it_history_blocks: Option<u64>,
    pub proof_cache_capacity: u64,
    pub rand_rb_config: ReliableBroadcastConfig,
    pub secret_share_rb_config: ReliableBroadcastConfig,
    /// Delay in ms before broadcasting secret share requests.
    pub secret_share_request_delay_ms: u64,
    /// Path to the digest key blob file (BCS-serialized DigestKey).
    /// Required for validators on non-test chains. For test chains, falls back to TEST_DIGEST_KEY.
    pub digest_key_blob_path: Option<PathBuf>,
    /// Path to the public parameters blob file (BCS-serialized PublicParameters).
    /// Required for validators on non-test chains. For test chains, falls back to TEST_PUBLIC_PARAMETERS.
    pub public_parameters_blob_path: Option<PathBuf>,
    pub num_bounded_executor_tasks: u64,
    pub enable_pre_commit: bool,
    pub max_pending_rounds_in_commit_vote_cache: u64,
    pub optimistic_sig_verification: bool,
    pub optimistic_rand_share_verification: bool,
    pub optimistic_secret_share_verification: bool,
    pub enable_round_timeout_msg: bool,
    pub enable_optimistic_proposal_rx: bool,
    pub enable_optimistic_proposal_tx: bool,
    // Number of tokio worker theads to use for the Consensus runtime.
    // If set to 0, it will be minimum of num_cpus/2 and DEFAULT_WORKER_THREADS.
    pub num_tokio_worker_threads: u16,
}

/// Deprecated
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum QcAggregatorType {
    #[default]
    NoDelay,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub enum ExecutionBackpressureMetric {
    Mean,
    Percentile(f64),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ExecutionBackpressureLookbackConfig {
    /// Look at execution time for this many last blocks
    pub num_blocks_to_look_at: usize,

    /// Only blocks above this threshold are treated as potentially needed recalibration
    /// This is needed as small blocks have overheads that are irrelevant to the transactions
    /// being executed.
    pub min_block_time_ms_to_activate: usize,

    /// Backpressure has a second check, where it only activates if
    /// at least `min_blocks_to_activate` are above `min_block_time_ms_to_activate`
    pub min_blocks_to_activate: usize,

    /// Out of blocks in the window, the metric to use for calibration.
    /// i.e. Percentile(0.5) means take a median of last `num_blocks_to_look_at` blocks.
    pub metric: ExecutionBackpressureMetric,
    /// Recalibrating max block size, to target blocks taking this long.
    pub target_block_time_ms: usize,
}

/// Execution backpressure which handles txn/s variance,
/// and adjusts block sizes to "recalibrate it" to wanted range.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ExecutionBackpressureTxnLimitConfig {
    pub lookback_config: ExecutionBackpressureLookbackConfig,
    /// A minimal number of transactions per block, even if calibration suggests otherwise
    /// To make sure backpressure doesn't become too aggressive.
    pub min_calibrated_txns_per_block: u64,
}

impl Default for ExecutionBackpressureTxnLimitConfig {
    fn default() -> Self {
        Self {
            lookback_config: ExecutionBackpressureLookbackConfig {
                num_blocks_to_look_at: 30,
                min_block_time_ms_to_activate: 50,
                min_blocks_to_activate: 10,
                metric: ExecutionBackpressureMetric::Percentile(0.5),
                target_block_time_ms: 150,
            },
            min_calibrated_txns_per_block: 30,
        }
    }
}

/// Execution backpressure which handles gas/s variance,
/// and adjusts gas limit to "recalibrate it" to wanted range.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ExecutionBackpressureGasLimitConfig {
    pub lookback_config: ExecutionBackpressureLookbackConfig,
    pub block_execution_overhead_ms: u64,
    pub min_calibrated_block_gas_limit: u64,
}

impl Default for ExecutionBackpressureGasLimitConfig {
    fn default() -> Self {
        Self {
            lookback_config: ExecutionBackpressureLookbackConfig {
                num_blocks_to_look_at: 30,
                min_block_time_ms_to_activate: 30,
                min_blocks_to_activate: 10,
                metric: ExecutionBackpressureMetric::Mean,
                target_block_time_ms: 150,
            },
            block_execution_overhead_ms: 10,
            min_calibrated_block_gas_limit: 50000,
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ExecutionBackpressureConfig {
    pub txn_limit: Option<ExecutionBackpressureTxnLimitConfig>,
    pub gas_limit: Option<ExecutionBackpressureGasLimitConfig>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct PipelineBackpressureValues {
    // At what latency does this backpressure level activate
    pub back_pressure_pipeline_latency_limit_ms: u64,
    pub max_sending_block_txns_after_filtering_override: u64,
    pub max_sending_block_bytes_override: u64,
    // If there is backpressure, giving some more breathing room to go through the backlog,
    // and making sure rounds don't go extremely fast (even if they are smaller blocks)
    // Set to a small enough value, so it is unlikely to affect proposer being able to finish the round in time.
    // If we want to dynamically increase it beyond quorum_store_poll_time,
    // we need to adjust timeouts other nodes use for the backpressured round.
    pub backpressure_proposal_delay_ms: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ChainHealthBackoffValues {
    pub backoff_if_below_participating_voting_power_percentage: usize,

    pub max_sending_block_txns_after_filtering_override: u64,
    pub max_sending_block_bytes_override: u64,

    pub backoff_proposal_delay_ms: u64,
}

impl Default for ConsensusConfig {
    fn default() -> ConsensusConfig {
        ConsensusConfig {
            max_network_channel_size: 1024,
            max_sending_block_txns: MAX_SENDING_BLOCK_TXNS,
            max_sending_block_txns_after_filtering: MAX_SENDING_BLOCK_TXNS_AFTER_FILTERING,
            max_sending_opt_block_txns_after_filtering: MAX_SENDING_OPT_BLOCK_TXNS_AFTER_FILTERING,
            max_sending_block_bytes: 3 * 1024 * 1024, // 3MB
            max_receiving_block_txns: *MAX_RECEIVING_BLOCK_TXNS,
            max_sending_inline_txns: 100,
            max_sending_inline_bytes: 200 * 1024,       // 200 KB
            max_receiving_block_bytes: 6 * 1024 * 1024, // 6MB
            max_pruned_blocks_in_mem: 100,
            mempool_executed_txn_timeout_ms: 1000,
            mempool_txn_pull_timeout_ms: 1000,
            round_initial_timeout_ms: 500,
            // 1.2^10 ~= 6.2
            // Timeout grows to ~6.2x initial in 10 steps, preserving the previous
            // max backed-off timeout of ~3000ms despite halving the initial timeout.
            round_timeout_backoff_exponent_base: 1.2,
            round_timeout_backoff_max_exponent: 10,
            safety_rules: SafetyRulesConfig::default(),
            sync_only: false,
            internal_per_key_channel_size: 10,
            quorum_store_pull_timeout_ms: 400,
            quorum_store_poll_time_ms: 200,
            // disable wait_for_full until fully tested
            // We never go above 20-30 pending blocks, so this disables it
            wait_for_full_blocks_above_pending_blocks: 100,
            // Max is 1, so 1.1 disables it.
            wait_for_full_blocks_above_recent_fill_threshold: 1.1,
            intra_consensus_channel_buffer_size: 10,
            quorum_store: QuorumStoreConfig::default(),

            // Voting backpressure is only used as a backup, to make sure pending rounds don't
            // increase uncontrollably, and we know when to go to state sync.
            // Considering block gas limit and pipeline backpressure should keep number of blocks
            // in the pipline very low, we can keep this limit pretty low, too.
            vote_back_pressure_limit: 12,
            max_commit_gap: 60,
            skip_sync_small_gap_rounds: Some(20),
            min_max_txns_in_block_after_filtering_from_backpressure: MIN_BLOCK_TXNS_AFTER_FILTERING,
            execution_backpressure: Some(ExecutionBackpressureConfig {
                txn_limit: Some(ExecutionBackpressureTxnLimitConfig::default()),
                gas_limit: Some(ExecutionBackpressureGasLimitConfig::default()),
            }),
            pipeline_backpressure: vec![
                PipelineBackpressureValues {
                    // pipeline_latency looks how long has the oldest block still in pipeline
                    // been in the pipeline.
                    // Block enters the pipeline after consensus orders it, and leaves the
                    // pipeline once quorum on execution result among validators has been reached
                    // (so-(badly)-called "commit certificate"), meaning 2f+1 validators have finished execution.
                    back_pressure_pipeline_latency_limit_ms: 1200,
                    max_sending_block_txns_after_filtering_override:
                        MAX_SENDING_BLOCK_TXNS_AFTER_FILTERING,
                    max_sending_block_bytes_override: 5 * 1024 * 1024,
                    backpressure_proposal_delay_ms: 25,
                },
                PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 1500,
                    max_sending_block_txns_after_filtering_override:
                        MAX_SENDING_BLOCK_TXNS_AFTER_FILTERING,
                    max_sending_block_bytes_override: 5 * 1024 * 1024,
                    backpressure_proposal_delay_ms: 50,
                },
                PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 1900,
                    max_sending_block_txns_after_filtering_override:
                        MAX_SENDING_BLOCK_TXNS_AFTER_FILTERING,
                    max_sending_block_bytes_override: 5 * 1024 * 1024,
                    backpressure_proposal_delay_ms: 100,
                },
                // with execution backpressure, only later start reducing block size
                PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 2500,
                    max_sending_block_txns_after_filtering_override: 1000,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backpressure_proposal_delay_ms: 150,
                },
                PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 3500,
                    max_sending_block_txns_after_filtering_override: 200,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backpressure_proposal_delay_ms: 150,
                },
                PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 4500,
                    max_sending_block_txns_after_filtering_override: 30,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backpressure_proposal_delay_ms: 150,
                },
                PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 6000,
                    // in practice, latencies and delay make it such that ~2 blocks/s is max,
                    // meaning that most aggressively we limit to ~10 TPS
                    // For transactions that are more expensive than that, we should
                    // instead rely on max gas per block to limit latency.
                    max_sending_block_txns_after_filtering_override: 5,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backpressure_proposal_delay_ms: 150,
                },
            ],
            window_for_chain_health: 100,
            chain_health_backoff: vec![
                ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 80,
                    max_sending_block_txns_after_filtering_override:
                        MAX_SENDING_BLOCK_TXNS_AFTER_FILTERING,
                    max_sending_block_bytes_override: 5 * 1024 * 1024,
                    backoff_proposal_delay_ms: 75,
                },
                ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 78,
                    max_sending_block_txns_after_filtering_override: 2000,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backoff_proposal_delay_ms: 150,
                },
                ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 76,
                    max_sending_block_txns_after_filtering_override: 500,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backoff_proposal_delay_ms: 150,
                },
                ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 74,
                    max_sending_block_txns_after_filtering_override: 100,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backoff_proposal_delay_ms: 150,
                },
                ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 72,
                    max_sending_block_txns_after_filtering_override: 25,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backoff_proposal_delay_ms: 150,
                },
                ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 70,
                    // in practice, latencies and delay make it such that ~2 blocks/s is max,
                    // meaning that most aggressively we limit to ~10 TPS
                    // For transactions that are more expensive than that, we should
                    // instead rely on max gas per block to limit latency.
                    max_sending_block_txns_after_filtering_override: 5,
                    max_sending_block_bytes_override: MIN_BLOCK_BYTES_OVERRIDE,
                    backoff_proposal_delay_ms: 150,
                },
            ],
            qc_aggregator_type: QcAggregatorType::default(),
            // This needs to fit into the network message size, so with quorum store it can be much bigger
            max_blocks_per_sending_request: 10,
            // TODO: this is for release compatibility, after release we can configure it to match the receiving max
            max_blocks_per_sending_request_quorum_store_override: 10,
            max_blocks_per_receiving_request: 10,
            max_blocks_per_receiving_request_quorum_store_override: 100,
            broadcast_vote: true,
            slim_vote_msgs: false,
            slim_opt_proposal_msgs: false,
            slim_proposal_msgs: false,
            slim_round_timeout_msgs: false,
            slim_future_vote_rounds: None,
            pq_checkpoint_interval_ms: 0,
            simple_it_checkpoint_blocks: None,
            simple_it_proven_batches: false,
            simple_it_key_dir: None,
            simple_it_registry_activation_epoch: None,
            simple_it_history_blocks: None,
            proof_cache_capacity: 10_000,
            rand_rb_config: ReliableBroadcastConfig {
                backoff_policy_base_ms: 2,
                backoff_policy_factor: 100,
                backoff_policy_max_delay_ms: 10000,
                rpc_timeout_ms: 10000,
            },
            secret_share_rb_config: ReliableBroadcastConfig {
                backoff_policy_base_ms: 2,
                backoff_policy_factor: 100,
                backoff_policy_max_delay_ms: 10000,
                rpc_timeout_ms: 10000,
            },
            secret_share_request_delay_ms: 300,
            digest_key_blob_path: None,
            public_parameters_blob_path: None,
            num_bounded_executor_tasks: 16,
            enable_pre_commit: true,
            max_pending_rounds_in_commit_vote_cache: 100,
            optimistic_sig_verification: true,
            optimistic_rand_share_verification: true,
            optimistic_secret_share_verification: true,
            enable_round_timeout_msg: true,
            enable_optimistic_proposal_rx: true,
            enable_optimistic_proposal_tx: true,
            num_tokio_worker_threads: 0,
        }
    }
}

impl ConsensusConfig {
    pub fn set_data_dir(&mut self, data_dir: PathBuf) {
        self.safety_rules.set_data_dir(data_dir);
    }

    pub fn enable_broadcast_vote(&mut self, enable: bool) {
        self.broadcast_vote = enable;
    }

    pub fn max_blocks_per_sending_request(&self, quorum_store_enabled: bool) -> u64 {
        if quorum_store_enabled {
            self.max_blocks_per_sending_request_quorum_store_override
        } else {
            self.max_blocks_per_sending_request
        }
    }

    pub fn max_blocks_per_receiving_request(&self, quorum_store_enabled: bool) -> u64 {
        if quorum_store_enabled {
            self.max_blocks_per_receiving_request_quorum_store_override
        } else {
            self.max_blocks_per_receiving_request
        }
    }

    fn sanitize_send_recv_block_limits(
        sanitizer_name: &str,
        config: &ConsensusConfig,
    ) -> Result<(), Error> {
        let send_recv_pairs = [
            (
                config.max_sending_block_txns,
                config.max_receiving_block_txns,
                "send < recv for txns",
            ),
            (
                config.max_sending_block_bytes,
                config.max_receiving_block_bytes,
                "send < recv for bytes",
            ),
        ];
        for (send, recv, label) in &send_recv_pairs {
            if *send > *recv {
                return Err(Error::ConfigSanitizerFailed(
                    sanitizer_name.to_owned(),
                    format!("Failed {}: {} > {}", label, *send, *recv),
                ));
            }
        }
        Ok(())
    }

    fn sanitize_batch_block_limits(
        sanitizer_name: &str,
        config: &ConsensusConfig,
    ) -> Result<(), Error> {
        // Note, we are strict here: receiver batch limits <= sender block limits
        let mut recv_batch_send_block_pairs = vec![
            (
                config.quorum_store.receiver_max_batch_txns as u64,
                config.max_sending_block_txns,
                "QS recv batch txns < max_sending_block_txns".to_string(),
            ),
            (
                config.quorum_store.receiver_max_batch_txns as u64,
                config.max_sending_block_txns_after_filtering,
                "QS recv batch txns < max_sending_block_txns_after_filtering ".to_string(),
            ),
            (
                config.quorum_store.receiver_max_batch_txns as u64,
                config.min_max_txns_in_block_after_filtering_from_backpressure,
                "QS recv batch txns < min_max_txns_in_block_after_filtering_from_backpressure"
                    .to_string(),
            ),
            (
                config.quorum_store.receiver_max_batch_bytes as u64,
                config.max_sending_block_bytes,
                "QS recv batch bytes < max_sending_block_bytes".to_string(),
            ),
        ];
        for backpressure_values in &config.pipeline_backpressure {
            recv_batch_send_block_pairs.push((
                config.quorum_store.receiver_max_batch_bytes as u64,
                backpressure_values.max_sending_block_bytes_override,
                format!(
                    "backpressure {} ms: QS recv batch bytes < max_sending_block_bytes_override",
                    backpressure_values.back_pressure_pipeline_latency_limit_ms,
                ),
            ));
        }
        for backoff_values in &config.chain_health_backoff {
            recv_batch_send_block_pairs.push((
                config.quorum_store.receiver_max_batch_bytes as u64,
                backoff_values.max_sending_block_bytes_override,
                format!(
                    "backoff {} %: bytes: QS recv batch bytes < max_sending_block_bytes_override",
                    backoff_values.backoff_if_below_participating_voting_power_percentage,
                ),
            ));
        }

        for (batch, block, label) in &recv_batch_send_block_pairs {
            if *batch > *block {
                return Err(Error::ConfigSanitizerFailed(
                    sanitizer_name.to_owned(),
                    format!("Failed {}: {} > {}", label, *batch, *block),
                ));
            }
        }
        Ok(())
    }
}

impl ConfigSanitizer for ConsensusConfig {
    fn sanitize(
        node_config: &NodeConfig,
        node_type: NodeType,
        chain_id: Option<ChainId>,
    ) -> Result<(), Error> {
        let sanitizer_name = Self::get_sanitizer_name();

        // Verify that the safety rules and quorum store configs are valid
        SafetyRulesConfig::sanitize(node_config, node_type, chain_id)?;
        QuorumStoreConfig::sanitize(node_config, node_type, chain_id)?;

        // Verify that the consensus-only feature is not enabled in mainnet
        if let Some(chain_id) = chain_id {
            if chain_id.is_mainnet() && is_consensus_only_perf_test_enabled() {
                return Err(Error::ConfigSanitizerFailed(
                    sanitizer_name,
                    "consensus-only-perf-test should not be enabled in mainnet!".to_string(),
                ));
            }
        }

        // Sender block limits must be <= receiver block limits
        Self::sanitize_send_recv_block_limits(&sanitizer_name, &node_config.consensus)?;

        // Quorum store batches must be <= consensus blocks
        Self::sanitize_batch_block_limits(&sanitizer_name, &node_config.consensus)?;

        Ok(())
    }
}

// TODO: Re-enable pre-commit for VFNs and PFNs once the feature supports
// a rollback mechanism (to tolerate execution divergence in fullnodes).
impl ConfigOptimizer for ConsensusConfig {
    fn optimize(
        node_config: &mut NodeConfig,
        local_config_yaml: &Value,
        node_type: NodeType,
        _chain_id: Option<ChainId>,
    ) -> Result<bool, Error> {
        let consensus_config = &mut node_config.consensus;
        let local_consensus_config_yaml = &local_config_yaml["consensus"];

        // Disable pre-commit for VFNs and PFNs (if they are not manually set)
        let mut modified_config = false;
        if local_consensus_config_yaml["enable_pre_commit"].is_null() && !node_type.is_validator() {
            consensus_config.enable_pre_commit = false;
            modified_config = true;
        }

        Ok(modified_config)
    }
}

/// Returns true iff consensus-only-perf-test is enabled
fn is_consensus_only_perf_test_enabled() -> bool {
    cfg_if! {
        if #[cfg(feature = "consensus-only-perf-test")] {
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_config_serialization() {
        let config = ConsensusConfig::default();
        let s = serde_yaml::to_string(&config).unwrap();

        serde_yaml::from_str::<ConsensusConfig>(&s).unwrap();
    }

    #[test]
    fn test_send_recv_block_txn_limits() {
        // Create a node config with invalid block txn limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                max_sending_block_txns: 100,
                max_receiving_block_txns: 50,
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error = ConsensusConfig::sanitize(
            &node_config,
            NodeType::ValidatorFullnode,
            Some(ChainId::testnet()),
        )
        .unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_send_recv_block_bytes_limits() {
        // Create a node config with invalid block byte limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                max_sending_block_bytes: 100,
                max_receiving_block_bytes: 50,
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error = ConsensusConfig::sanitize(
            &node_config,
            NodeType::ValidatorFullnode,
            Some(ChainId::testnet()),
        )
        .unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_send_recv_block_txn_override() {
        // Create a node config with invalid block txn limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                max_sending_block_txns: 100,
                max_receiving_block_txns: 50,
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error = ConsensusConfig::sanitize(
            &node_config,
            NodeType::ValidatorFullnode,
            Some(ChainId::testnet()),
        )
        .unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_send_recv_block_byte_override() {
        // Create a node config with invalid block byte limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                max_sending_block_bytes: 100,
                max_receiving_block_bytes: 50,
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error = ConsensusConfig::sanitize(
            &node_config,
            NodeType::ValidatorFullnode,
            Some(ChainId::testnet()),
        )
        .unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_invalid_batch_txn_limits() {
        // Create a node config with invalid batch txn limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                max_sending_block_txns: 100,
                quorum_store: QuorumStoreConfig {
                    receiver_max_batch_txns: 101,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error =
            ConsensusConfig::sanitize(&node_config, NodeType::ValidatorFullnode, None).unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_invalid_batch_byte_limits() {
        // Create a node config with invalid batch byte limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                max_sending_block_bytes: 100,
                quorum_store: QuorumStoreConfig {
                    receiver_max_batch_bytes: 101,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error =
            ConsensusConfig::sanitize(&node_config, NodeType::ValidatorFullnode, None).unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_invalid_pipeline_backpressure_txn_limits() {
        // Create a node config with invalid pipeline backpressure txn limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                pipeline_backpressure: vec![PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 0,
                    max_sending_block_txns_after_filtering_override: 350,
                    max_sending_block_bytes_override: 0,
                    backpressure_proposal_delay_ms: 0,
                }],
                quorum_store: QuorumStoreConfig {
                    receiver_max_batch_txns: 250,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error = ConsensusConfig::sanitize(
            &node_config,
            NodeType::ValidatorFullnode,
            Some(ChainId::testnet()),
        )
        .unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_invalid_pipeline_backpressure_byte_limits() {
        // Create a node config with invalid pipeline backpressure byte limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                pipeline_backpressure: vec![PipelineBackpressureValues {
                    back_pressure_pipeline_latency_limit_ms: 0,
                    max_sending_block_txns_after_filtering_override: 251,
                    max_sending_block_bytes_override: 100,
                    backpressure_proposal_delay_ms: 0,
                }],
                quorum_store: QuorumStoreConfig {
                    receiver_max_batch_bytes: 2_000_000,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error =
            ConsensusConfig::sanitize(&node_config, NodeType::ValidatorFullnode, None).unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_invalid_chain_health_backoff_txn_limits() {
        // Create a node config with invalid chain health backoff txn limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                chain_health_backoff: vec![ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 0,
                    max_sending_block_txns_after_filtering_override: 100,
                    max_sending_block_bytes_override: 0,
                    backoff_proposal_delay_ms: 0,
                }],
                quorum_store: QuorumStoreConfig {
                    receiver_max_batch_txns: 251,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error =
            ConsensusConfig::sanitize(&node_config, NodeType::ValidatorFullnode, None).unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_invalid_chain_health_backoff_byte_limits() {
        // Create a node config with invalid chain health backoff byte limits
        let node_config = NodeConfig {
            consensus: ConsensusConfig {
                chain_health_backoff: vec![ChainHealthBackoffValues {
                    backoff_if_below_participating_voting_power_percentage: 0,
                    max_sending_block_txns_after_filtering_override: 0,
                    max_sending_block_bytes_override: 100,
                    backoff_proposal_delay_ms: 0,
                }],
                quorum_store: QuorumStoreConfig {
                    receiver_max_batch_bytes: 2_000_000,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };

        // Sanitize the config and verify that it fails
        let error =
            ConsensusConfig::sanitize(&node_config, NodeType::ValidatorFullnode, None).unwrap_err();
        assert!(matches!(error, Error::ConfigSanitizerFailed(_, _)));
    }

    #[test]
    fn test_optimize_pre_commit() {
        // Create a node config with pre-commit enabled
        let mut node_config = create_config_with_pre_commit_enabled();

        // Optimize the config for a validator
        let modified_config = ConsensusConfig::optimize(
            &mut node_config,
            &serde_yaml::from_str("{}").unwrap(), // An empty local config,
            NodeType::Validator,
            None,
        )
        .unwrap();

        // Verify that the config was not modified, and that pre-commit is still enabled
        assert!(!modified_config);
        assert!(node_config.consensus.enable_pre_commit);

        // Next, optimize the config for a validator fullnode
        let modified_config = ConsensusConfig::optimize(
            &mut node_config,
            &serde_yaml::from_str("{}").unwrap(), // An empty local config,
            NodeType::ValidatorFullnode,
            None,
        )
        .unwrap();

        // Verify that the config was modified, and that pre-commit is disabled
        assert!(modified_config);
        assert!(!node_config.consensus.enable_pre_commit);

        // Create a node config with pre-commit enabled
        let mut node_config = create_config_with_pre_commit_enabled();

        // Create a local config with pre-commit manually enabled
        let local_config_yaml = serde_yaml::from_str(
            r#"
            consensus:
                enable_pre_commit: false
            "#,
        )
        .unwrap();

        // Optimize the config for a public fullnode (using the local config)
        let modified_config = ConsensusConfig::optimize(
            &mut node_config,
            &local_config_yaml,
            NodeType::PublicFullnode,
            None,
        )
        .unwrap();

        // Verify that the config was not modified, and that pre-commit is still enabled
        assert!(!modified_config);
        assert!(node_config.consensus.enable_pre_commit);
    }

    /// Creates a node config with pre-commit enabled
    fn create_config_with_pre_commit_enabled() -> NodeConfig {
        NodeConfig {
            consensus: ConsensusConfig {
                enable_pre_commit: true,
                ..Default::default()
            },
            ..Default::default()
        }
    }
}
