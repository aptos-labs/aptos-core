// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::ungrouped::{
    background_traffic_for_sweep, background_traffic_for_sweep_with_latency,
    RELIABLE_REAL_ENV_PROGRESS_THRESHOLD,
};
use crate::{
    suites::ungrouped::{optimize_for_maximum_throughput, optimize_state_sync_for_throughput},
    TestCommand,
};
use aptos_forge::{
    args::TransactionTypeArg,
    prometheus_metrics::LatencyBreakdownSlice,
    success_criteria::{
        LatencyBreakdownThreshold, LatencyType, MetricsThreshold, StateProgressThreshold,
        SuccessCriteria, SystemMetricsThreshold,
    },
    AccountType, EmitJobMode, EmitJobRequest, EntryPoints, ForgeConfig, NetworkTest,
    NodeResourceOverride, TransactionType,
};
use aptos_sdk::types::on_chain_config::{
    BlockGasLimitType, FeatureFlag, Features, OnChainChunkyDKGConfig, OnChainConsensusConfig,
    OnChainExecutionConfig, OnChainRandomnessConfig, TransactionShufflerType,
};
use aptos_testcases::{
    chunky_dkg_quorum_loss_test::ChunkyDkgQuorumLossTest,
    load_vs_perf_benchmark::{LoadVsPerfBenchmark, TransactionWorkload, Workloads},
    multi_region_network_test::MultiRegionNetworkEmulationTest,
    performance_test::PerformanceBenchmark,
    remote_emitters_test::RemoteEmittersTest,
    skewed_load_test::SkewedLoadTest,
    two_traffics_test::TwoTrafficsTest,
    CompositeNetworkTest,
};
use std::{num::NonZeroUsize, sync::Arc, time::Duration};

/// Whether to enable the fullnode failure test in the max load test
// TODO: re-enable this after the flakes are removed!
const ENABLE_FULLNODE_FAILURE_TEST: bool = false;

/// Attempts to match the test name to a realistic-env test
pub(crate) fn get_realistic_env_test(
    test_name: &str,
    duration: Duration,
    test_cmd: &TestCommand,
) -> Option<ForgeConfig> {
    let test = match test_name {
        "realistic_env_max_load_large" => {
            realistic_env_max_load_test(duration, test_cmd, 20, 10, 0)
        },
        "realistic_env_max_load_50_validators" => {
            realistic_env_max_load_50_validators_test(duration, false, AccountType::Local, 0)
        },
        "realistic_env_max_load_50_validators_slim" => {
            realistic_env_max_load_50_validators_test(duration, true, AccountType::Local, 0)
        },
        "realistic_env_max_load_50_validators_pq_checkpoint_10s" => {
            realistic_env_max_load_50_validators_test(duration, false, AccountType::Local, 10_000)
        },
        "realistic_env_max_load_50_validators_pq_checkpoint_1s" => {
            realistic_env_max_load_50_validators_test(duration, false, AccountType::Local, 1_000)
        },
        "realistic_env_max_load_50_validators_falcon_txns" => {
            realistic_env_max_load_50_validators_test(duration, false, AccountType::FnDsa512, 0)
        },
        "realistic_env_max_load_50_validators_falcon_txns_slim" => {
            realistic_env_max_load_50_validators_test(duration, true, AccountType::FnDsa512, 0)
        },
        "realistic_env_max_load_50_validators_slh_dsa_txns" => {
            realistic_env_max_load_remote_emitters_test(
                duration,
                50,
                14,
                AccountType::SlhDsa,
                "slh-dsa",
            )
        },
        // A small run that checks the emitter pods before the 50-validator run.
        "realistic_env_max_load_10_validators_slh_dsa_txns_pilot" => {
            realistic_env_max_load_remote_emitters_test(
                duration,
                10,
                2,
                AccountType::SlhDsa,
                "slh-dsa",
            )
        },
        "realistic_env_load_sweep" => realistic_env_load_sweep_test(),
        "realistic_env_workload_sweep" => realistic_env_workload_sweep_test(),
        "realistic_env_orderbook_workload_sweep" => realistic_env_orderbook_workload_sweep_bench(),
        "realistic_env_fairness_workload_sweep" => realistic_env_fairness_workload_sweep(),
        "realistic_env_graceful_workload_sweep" => realistic_env_graceful_workload_sweep(),
        "realistic_env_graceful_overload" => realistic_env_graceful_overload(duration),
        "realistic_network_tuned_for_throughput" => realistic_network_tuned_for_throughput_test(),
        "realistic_env_max_load_encrypted" => realistic_env_max_load_encrypted_test(duration),
        "realistic_env_max_load_encrypted_mix" => {
            realistic_env_max_load_encrypted_mix_test(duration)
        },
        "realistic_env_max_load_randomness" => realistic_env_max_load_randomness_test(duration),
        "realistic_env_max_load_randomness_mixed" => {
            realistic_env_max_load_randomness_mixed_test(duration)
        },
        "realistic_env_chunky_dkg_epoch_change" => {
            realistic_env_chunky_dkg_epoch_change_test(duration)
        },
        "realistic_env_chunky_dkg_quorum_loss" => {
            realistic_env_chunky_dkg_quorum_loss_test(duration)
        },
        _ => {
            if let Some(interval_ms) = parse_pq_checkpoint_test_name(test_name) {
                realistic_env_max_load_50_validators_test(
                    duration,
                    false,
                    AccountType::Local,
                    interval_ms,
                )
            } else if let Some((num_validators, num_pods)) =
                parse_slh_dsa_remote_emitters_test_name(test_name)
            {
                realistic_env_max_load_remote_emitters_test(
                    duration,
                    num_validators,
                    num_pods,
                    AccountType::SlhDsa,
                    "slh-dsa",
                )
            } else if let Some(params) = ConstLoadTestParams::parse(test_name) {
                realistic_env_const_load_test(duration, params)
            } else {
                return None; // The test name does not match a realistic-env test
            }
        },
    };
    Some(test)
}

/// Parses `realistic_env_max_load_<validators>_validators_slh_dsa_txns_<pods>_pods`, so that
/// one build can run any number of validators and emitter pods.
fn parse_slh_dsa_remote_emitters_test_name(test_name: &str) -> Option<(usize, usize)> {
    let rest = test_name.strip_prefix("realistic_env_max_load_")?;
    let (num_validators, rest) = rest.split_once("_validators_slh_dsa_txns_")?;
    let num_pods = rest.strip_suffix("_pods")?;
    Some((num_validators.parse().ok()?, num_pods.parse().ok()?))
}

/// Parses `realistic_env_max_load_50_validators_pq_checkpoint_<interval>ms`, so that one build
/// can run any checkpoint interval. An interval of 1 ms checkpoints every block.
fn parse_pq_checkpoint_test_name(test_name: &str) -> Option<u64> {
    test_name
        .strip_prefix("realistic_env_max_load_50_validators_pq_checkpoint_")?
        .strip_suffix("ms")?
        .parse()
        .ok()
        .filter(|interval_ms| *interval_ms > 0)
}

pub(crate) fn realistic_env_sweep_wrap(
    num_validators: usize,
    num_fullnodes: usize,
    test: LoadVsPerfBenchmark,
) -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_fullnodes)
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            config.execution.processed_transactions_detailed_counters = true;
        }))
        .add_network_test(wrap_with_realistic_env(num_validators, test))
        // Test inherits the main EmitJobRequest, so update here for more precise latency measurements.
        // mint_to_root allows the framework account to auto-refill its own balance between workloads
        // (needed because the 10x gas cost increase makes multi-workload sweeps exhaust the source account).
        .with_emit_job(
            EmitJobRequest::default()
                .latency_polling_interval(Duration::from_millis(100))
                .set_mint_to_root(),
        )
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            // no epoch change.
            helm_values["chain"]["epoch_duration_secs"] = (24 * 3600).into();
        }))
        .with_success_criteria(
            SuccessCriteria::new(0)
                .add_no_restarts()
                .add_wait_for_catchup_s(60)
                .add_chain_progress(RELIABLE_REAL_ENV_PROGRESS_THRESHOLD.clone()),
        )
}

pub(crate) fn realistic_env_load_sweep_test() -> ForgeConfig {
    realistic_env_sweep_wrap(20, 10, LoadVsPerfBenchmark {
        test: Box::new(PerformanceBenchmark),
        workloads: Workloads::TPS(vec![10, 100, 1000, 3000, 5000, 7000]),
        criteria: [
            (9, 0.9, 1.0, 1.2, 0),
            (95, 0.9, 1.1, 1.2, 0),
            (950, 1.2, 1.3, 2.0, 0),
            (2900, 1.4, 2.2, 2.5, 0),
            (4800, 2.0, 2.5, 3.0, 0),
            (6700, 2.5, 3.5, 5.0, 0),
            // TODO add 9k or 10k. Allow some expired transactions (high-load)
        ]
        .into_iter()
        .map(
            |(min_tps, max_lat_p50, max_lat_p90, max_lat_p99, max_expired_tps)| {
                SuccessCriteria::new(min_tps)
                    .add_max_expired_tps(max_expired_tps as f64)
                    .add_max_failed_submission_tps(0.0)
                    .add_latency_threshold(max_lat_p50, LatencyType::P50)
                    .add_latency_threshold(max_lat_p90, LatencyType::P90)
                    .add_latency_threshold(max_lat_p99, LatencyType::P99)
            },
        )
        .collect(),
        background_traffic: background_traffic_for_sweep(5),
    })
}

pub(crate) fn realistic_env_workload_sweep_test() -> ForgeConfig {
    realistic_env_sweep_wrap(7, 3, LoadVsPerfBenchmark {
        test: Box::new(PerformanceBenchmark),
        workloads: Workloads::TRANSACTIONS(vec![
            TransactionWorkload::new(TransactionTypeArg::CoinTransfer, 20000),
            TransactionWorkload::new(TransactionTypeArg::NoOp, 20000).with_num_modules(100),
            TransactionWorkload::new(TransactionTypeArg::ModifyGlobalResource, 6000)
                .with_transactions_per_account(1),
            TransactionWorkload::new(TransactionTypeArg::TokenV2AmbassadorMint, 20000),
            // TODO(ibalajiarun): this is disabled due to Forge Stable failure on PosToProposal latency.
            TransactionWorkload::new(TransactionTypeArg::PublishPackage, 200)
                .with_transactions_per_account(1),
        ]),
        // Investigate/improve to make latency more predictable on different workloads
        criteria: [
            (7000, 100, 0.3 + 0.5, 0.5, 0.5),
            (8500, 100, 0.3 + 0.5, 0.5, 0.4),
            (2000, 300, 0.3 + 2.0, 0.6, 1.0),
            (3200, 500, 0.3 + 2.0, 0.7, 0.8),
            // TODO - pos-to-proposal is set to high, until it is calibrated/understood.
            (28, 5, 0.3 + 15.0, 0.7, 1.0),
        ]
        .into_iter()
        .map(
            |(
                min_tps,
                max_expired,
                mempool_to_block_creation,
                proposal_to_ordered,
                ordered_to_commit,
            )| {
                SuccessCriteria::new(min_tps)
                    .add_max_expired_tps(max_expired as f64)
                    .add_max_failed_submission_tps(200.0)
                    .add_no_restarts()
                    .add_latency_breakdown_threshold(LatencyBreakdownThreshold::new_strict(vec![
                        (
                            LatencyBreakdownSlice::MempoolToBlockCreation,
                            mempool_to_block_creation,
                        ),
                        (
                            LatencyBreakdownSlice::ConsensusProposalToOrdered,
                            proposal_to_ordered,
                        ),
                        (
                            LatencyBreakdownSlice::ConsensusOrderedToCommit,
                            ordered_to_commit,
                        ),
                    ]))
            },
        )
        .collect(),
        background_traffic: background_traffic_for_sweep(5),
    })
}

pub(crate) fn realistic_env_orderbook_workload_sweep_bench() -> ForgeConfig {
    realistic_env_sweep_wrap(7, 3, LoadVsPerfBenchmark {
        test: Box::new(PerformanceBenchmark),
        workloads: Workloads::TRANSACTIONS(vec![
            TransactionWorkload::new(
                TransactionTypeArg::OrderBookBalancedMatches25Pct1Market,
                1000,
            ),
            TransactionWorkload::new(
                TransactionTypeArg::OrderBookBalancedMatches25Pct50Markets,
                5000,
            ),
            TransactionWorkload::new(
                TransactionTypeArg::OrderBookBalancedMatches80Pct1Market,
                1000,
            ),
            TransactionWorkload::new(
                TransactionTypeArg::OrderBookBalancedMatches80Pct50Markets,
                5000,
            ),
            TransactionWorkload::new(
                TransactionTypeArg::OrderBookBalancedSizeSkewed80Pct1Market,
                1000,
            ),
            TransactionWorkload::new(
                TransactionTypeArg::OrderBookBalancedSizeSkewed80Pct50Markets,
                5000,
            ),
            TransactionWorkload::new(TransactionTypeArg::OrderBookNoMatches1Market, 1000),
            TransactionWorkload::new(TransactionTypeArg::OrderBookNoMatches50Markets, 5000),
        ]),
        criteria: [
            (350, 100, 0.3 + 1.0, 0.4, 0.2),
            (1700, 100, 0.3 + 1.0, 0.4, 0.5),
            (350, 300, 0.3 + 1.0, 0.4, 0.2),
            (2000, 500, 0.3 + 1.0, 0.4, 0.5),
            (320, 5, 0.3 + 1.0, 0.4, 0.25),
            (1500, 5, 0.3 + 1.5, 0.4, 0.5),
            (320, 100, 0.3 + 1.0, 0.4, 0.2),
            (1700, 100, 0.3 + 1.0, 0.4, 0.7),
        ]
        .into_iter()
        .map(
            |(
                min_tps,
                max_expired,
                mempool_to_block_creation,
                proposal_to_ordered,
                ordered_to_commit,
            )| {
                SuccessCriteria::new(min_tps)
                    .add_max_expired_tps(max_expired as f64)
                    .add_max_failed_submission_tps(200.0)
                    .add_no_restarts()
                    .add_latency_breakdown_threshold(LatencyBreakdownThreshold::new_strict(vec![
                        (
                            LatencyBreakdownSlice::MempoolToBlockCreation,
                            mempool_to_block_creation,
                        ),
                        (
                            LatencyBreakdownSlice::ConsensusProposalToOrdered,
                            proposal_to_ordered,
                        ),
                        (
                            LatencyBreakdownSlice::ConsensusOrderedToCommit,
                            ordered_to_commit,
                        ),
                    ]))
            },
        )
        .collect(),
        background_traffic: background_traffic_for_sweep(5),
    })
}

pub(crate) fn realistic_env_fairness_workload_sweep() -> ForgeConfig {
    realistic_env_sweep_wrap(7, 3, LoadVsPerfBenchmark {
        test: Box::new(PerformanceBenchmark),
        workloads: Workloads::TRANSACTIONS(vec![
            // Very high gas
            TransactionWorkload::new(
                TransactionTypeArg::ResourceGroupsGlobalWriteAndReadTag1KB,
                100000,
            ),
            TransactionWorkload::new(TransactionTypeArg::VectorPicture30k, 20000),
            TransactionWorkload::new(TransactionTypeArg::SmartTablePicture1MWith256Change, 4000)
                .with_transactions_per_account(1),
        ]),
        criteria: Vec::new(),
        background_traffic: background_traffic_for_sweep_with_latency(
            &[(2.0, 3.0, 8.0), (0.1, 25.0, 30.0), (0.1, 30.0, 45.0)],
            false,
        ),
    })
}

pub(crate) fn realistic_env_graceful_workload_sweep() -> ForgeConfig {
    realistic_env_sweep_wrap(7, 3, LoadVsPerfBenchmark {
        test: Box::new(PerformanceBenchmark),
        workloads: Workloads::TRANSACTIONS(vec![
            // do account generation first, to fill up a storage a bit.
            TransactionWorkload::new_const_tps(TransactionTypeArg::AccountGeneration, 2 * 7000),
            // Very high gas
            TransactionWorkload::new_const_tps(
                TransactionTypeArg::ResourceGroupsGlobalWriteAndReadTag1KB,
                3 * 1800,
            ),
            TransactionWorkload::new_const_tps(
                TransactionTypeArg::SmartTablePicture1MWith256Change,
                3 * 14,
            ),
            TransactionWorkload::new_const_tps(
                TransactionTypeArg::SmartTablePicture1MWith1KChangeExceedsLimit,
                3 * 12,
            ),
            TransactionWorkload::new_const_tps(TransactionTypeArg::VectorPicture30k, 3 * 150),
            TransactionWorkload::new_const_tps(TransactionTypeArg::ModifyGlobalFlagAggV2, 3 * 3500),
            // publishing package - executes sequentially
            TransactionWorkload::new_const_tps(TransactionTypeArg::PublishPackage, 3 * 150)
                .with_transactions_per_account(1),
        ]),
        criteria: Vec::new(),
        background_traffic: background_traffic_for_sweep_with_latency(
            &[
                (0.1, 4.0, 5.0),
                (0.1, 2.2, 3.0),
                (0.1, 3.5, 5.0),
                (0.1, 4.0, 6.0),
                // TODO - p50 and p90 is set to high, until it is calibrated/understood.
                (0.1, 3.0, 5.0),
                // TODO - p50 and p90 is set to high, until it is calibrated/understood.
                (0.1, 5.0, 10.0),
                // TODO - p50 and p90 is set to high, until it is calibrated/understood.
                (0.1, 3.0, 10.0),
            ],
            true,
        ),
    })
    .with_emit_job(
        EmitJobRequest::default()
            .txn_expiration_time_secs(20)
            .init_gas_price_multiplier(5)
            .init_expiration_multiplier(6.0),
    )
}

pub(crate) fn realistic_env_graceful_overload(duration: Duration) -> ForgeConfig {
    let num_validators = 20;
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(20)
        .add_network_test(wrap_with_realistic_env(num_validators, TwoTrafficsTest {
            inner_traffic: EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 30000 })
                .init_gas_price_multiplier(20),
            inner_success_criteria: SuccessCriteria::new(7500),
        }))
        // First start higher gas-fee traffic, to not cause issues with TxnEmitter setup - account creation
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 1000 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE),
        )
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            config.execution.processed_transactions_detailed_counters = true;
        }))
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 300.into();
        }))
        .with_success_criteria(
            SuccessCriteria::new(900)
                .add_no_restarts()
                .add_wait_for_catchup_s(180) // 3 minutes
                .add_system_metrics_threshold(SystemMetricsThreshold::new(
                    // overload test uses more CPUs than others, so increase the limit
                    // Check that we don't use more than 28 CPU cores for 20% of the time.
                    MetricsThreshold::new(28.0, 20),
                    // TODO(ibalajiarun): Investigate the high utilization and adjust accordingly.
                    // Check that we don't use more than final expected memory for more than 20% of the time.
                    MetricsThreshold::new_gb(26.0 + 8.0 * (duration.as_secs_f64() / 3600.0), 20),
                ))
                .add_latency_threshold(10.0, LatencyType::P50)
                .add_latency_threshold(30.0, LatencyType::P90)
                .add_chain_progress(RELIABLE_REAL_ENV_PROGRESS_THRESHOLD.clone()),
        )
}

pub(crate) fn realistic_env_max_load_test(
    duration: Duration,
    test_cmd: &TestCommand,
    num_validators: usize,
    num_vfns: usize,
    num_pfns: usize,
) -> ForgeConfig {
    // Check if HAProxy is enabled
    let ha_proxy = if let TestCommand::K8sSwarm(k8s) = test_cmd {
        k8s.enable_haproxy
    } else {
        false
    };

    // Determine if this is a long running test
    let duration_secs = duration.as_secs();
    let long_running = duration_secs >= 2400;

    // resource override for long_running tests
    let resource_override = if long_running {
        NodeResourceOverride {
            storage_gib: Some(1000), // long running tests need more storage
            ..NodeResourceOverride::default()
        }
    } else {
        NodeResourceOverride::default() // no overrides
    };

    let mut success_criteria = SuccessCriteria::new(85)
        .add_system_metrics_threshold(SystemMetricsThreshold::new(
            // Check that we don't use more than 18 CPU cores for 15% of the time.
            MetricsThreshold::new(25.0, 15),
            // Check that we don't use more than final expected memory for more than 20% of the time.
            MetricsThreshold::new_gb(26.0 + 8.0 * (duration_secs as f64 / 3600.0), 20),
        ))
        .add_no_restarts()
        .add_wait_for_catchup_s(
            // Give at least 60s for catchup, give 10% of the run for longer durations.
            (duration.as_secs() / 10).max(60),
        )
        .add_latency_threshold(3.6, LatencyType::P50)
        .add_latency_threshold(4.8, LatencyType::P70)
        .add_chain_progress(StateProgressThreshold {
            max_non_epoch_no_progress_secs: 15.0,
            max_epoch_no_progress_secs: 16.0,
            max_non_epoch_round_gap: 4,
            max_epoch_round_gap: 4,
        });

    // If the test is short lived, we should verify that there are no fullnode failures
    if !long_running && ENABLE_FULLNODE_FAILURE_TEST {
        success_criteria = success_criteria.add_no_fullnode_failures();
    }

    if !ha_proxy {
        success_criteria = success_criteria.add_latency_breakdown_threshold(
            LatencyBreakdownThreshold::new_with_breach_pct(
                vec![
                    // quorum store backpressure is relaxed, so queueing happens here
                    (LatencyBreakdownSlice::MempoolToBlockCreation, 0.35 + 3.25),
                    // can be adjusted down if less backpressure
                    (LatencyBreakdownSlice::ConsensusProposalToOrdered, 0.85),
                    // can be adjusted down if less backpressure
                    (LatencyBreakdownSlice::ConsensusOrderedToCommit, 1.0),
                ],
                5,
            ),
        )
    }

    // Create the test
    let mempool_backlog = if ha_proxy { 14000 } else { 19000 };
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_vfns)
        .add_network_test(wrap_with_realistic_env(num_validators, TwoTrafficsTest {
            inner_traffic: EmitJobRequest::default()
                .mode(EmitJobMode::MaxLoad { mempool_backlog })
                .init_gas_price_multiplier(20),
            inner_success_criteria: SuccessCriteria::new(
                if ha_proxy {
                    7000
                } else if long_running {
                    // This is for forge stable
                    11000
                } else {
                    // During land time we want to be less strict, otherwise we flaky fail
                    10000
                },
            ),
        }))
        .with_genesis_helm_config_fn(Arc::new(move |helm_values| {
            // Have single epoch change in land blocking, and a few on long-running
            helm_values["chain"]["epoch_duration_secs"] =
                (if long_running { 600 } else { 300 }).into();
            helm_values["chain"]["on_chain_consensus_config"] =
                serde_yaml::to_value(OnChainConsensusConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["on_chain_execution_config"] =
                serde_yaml::to_value(OnChainExecutionConfig::default_for_genesis())
                    .expect("must serialize");
        }))
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            // Allow validator-PFN connections
            config.base.enable_validator_pfn_connections = true;
        }))
        .with_fullnode_override_node_config_fn(Arc::new(|config, _| {
            // Increase the consensus observer fallback thresholds
            config
                .consensus_observer
                .observer_fallback_progress_threshold_ms = 30_000; // 30 seconds
            config
                .consensus_observer
                .observer_fallback_sync_lag_threshold_ms = 45_000; // 45 seconds
        }))
        .with_pfn_override_node_config_fn(Arc::new(|config, _| {
            // Allow validator-PFN connections
            config.base.enable_validator_pfn_connections = true;

            // Enable consensus observer and increase fallback thresholds
            config.consensus_observer.observer_enabled = true;
            config
                .consensus_observer
                .observer_fallback_progress_threshold_ms = 30_000; // 30 seconds
            config
                .consensus_observer
                .observer_fallback_sync_lag_threshold_ms = 45_000; // 45 seconds
        }))
        // First start higher gas-fee traffic, to not cause issues with TxnEmitter setup - account creation
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 100 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE)
                .latency_polling_interval(Duration::from_millis(100)),
        )
        .with_success_criteria(success_criteria)
        .with_validator_resource_override(resource_override)
        .with_fullnode_resource_override(resource_override)
        .with_num_pfns(num_pfns)
}

/// Max load on 50 validators. Use it to compare two builds, for example a default build
/// and a `pq-consensus` build. The success criteria are loose: this test measures, it
/// does not gate.
///
/// Randomness, Chunky DKG, and encrypted transactions are off, so that the consensus
/// signatures are the only change between the two builds. With `slim_vote_msgs`, validators
/// send votes without SyncInfo and order votes without QC. `account_type` selects the key
/// type of the accounts that send the user transactions.
/// `pq_checkpoint_interval_ms` turns on post-quantum checkpoints of committed blocks when
/// it is not 0.
pub(crate) fn realistic_env_max_load_50_validators_test(
    duration: Duration,
    slim_vote_msgs: bool,
    account_type: AccountType,
    pq_checkpoint_interval_ms: u64,
) -> ForgeConfig {
    let num_validators = 50;
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .add_network_test(wrap_with_realistic_env(num_validators, TwoTrafficsTest {
            inner_traffic: EmitJobRequest::default()
                .mode(EmitJobMode::MaxLoad {
                    mempool_backlog: 19000,
                })
                .init_gas_price_multiplier(20)
                .account_type(account_type),
            inner_success_criteria: SuccessCriteria::new(100),
        }))
        .with_genesis_helm_config_fn(Arc::new(max_load_50_validators_genesis))
        .with_validator_override_node_config_fn(Arc::new(move |config, _| {
            config.consensus.slim_vote_msgs = slim_vote_msgs;
            config.consensus.pq_checkpoint_interval_ms = pq_checkpoint_interval_ms;
        }))
        // Higher gas-fee traffic at a constant rate. Its latency is the headline latency.
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 100 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE)
                .latency_polling_interval(Duration::from_millis(100))
                .account_type(account_type),
        )
        // The global TPS check applies to the 100 TPS traffic above, so require less than 100.
        .with_success_criteria(
            SuccessCriteria::new(50)
                .add_no_restarts()
                .add_wait_for_catchup_s((duration.as_secs() / 10).max(60))
                .add_chain_progress(StateProgressThreshold {
                    max_non_epoch_no_progress_secs: 30.0,
                    max_epoch_no_progress_secs: 30.0,
                    max_non_epoch_round_gap: 8,
                    max_epoch_round_gap: 8,
                }),
        )
}

/// The default on-chain execution config, with its block output limit times `multiplier`.
fn scaled_block_output_execution_config(multiplier: u64) -> OnChainExecutionConfig {
    let mut execution_config = OnChainExecutionConfig::default_for_genesis();
    let block_gas_limit_type = match &mut execution_config {
        OnChainExecutionConfig::Missing
        | OnChainExecutionConfig::V1(_)
        | OnChainExecutionConfig::V2(_)
        | OnChainExecutionConfig::V3(_) => {
            panic!("The default execution config has no block output limit")
        },
        OnChainExecutionConfig::V4(config) => &mut config.block_gas_limit_type,
        OnChainExecutionConfig::V5(config) => &mut config.block_gas_limit_type,
        OnChainExecutionConfig::V6(config) => &mut config.block_gas_limit_type,
        OnChainExecutionConfig::V7(config) => &mut config.block_gas_limit_type,
    };
    match block_gas_limit_type {
        BlockGasLimitType::ComplexLimitV1 {
            block_output_limit: Some(block_output_limit),
            ..
        } => *block_output_limit = block_output_limit.saturating_mul(multiplier),
        BlockGasLimitType::ComplexLimitV1 {
            block_output_limit: None,
            ..
        }
        | BlockGasLimitType::NoLimit
        | BlockGasLimitType::Limit(_) => {
            panic!("The default execution config has no block output limit")
        },
    }
    execution_config
}

/// Genesis for the 50-validator max load tests: randomness, Chunky DKG, and encrypted
/// transactions are off, so that signature schemes are the only change between builds.
pub(super) fn max_load_50_validators_genesis(helm_values: &mut serde_yaml::Value) {
    helm_values["chain"]["epoch_duration_secs"] = 300.into();
    helm_values["chain"]["on_chain_consensus_config"] =
        serde_yaml::to_value(OnChainConsensusConfig::default_for_genesis())
            .expect("must serialize");
    helm_values["chain"]["on_chain_execution_config"] =
        serde_yaml::to_value(OnChainExecutionConfig::default_for_genesis())
            .expect("must serialize");
    helm_values["chain"]["randomness_config_override"] =
        serde_yaml::to_value(OnChainRandomnessConfig::default_disabled()).expect("must serialize");
    helm_values["chain"]["chunky_dkg_config_override"] =
        serde_yaml::to_value(OnChainChunkyDKGConfig::default_disabled()).expect("must serialize");
    let mut features = Features::default();
    features.disable(FeatureFlag::ENCRYPTED_TRANSACTIONS);
    helm_values["chain"]["initial_features_override"] =
        serde_yaml::to_value(features).expect("must serialize");
}

/// Resources of one emitter pod for transactions with slow signing. One pod uses one node
/// of the validator node pool.
const REMOTE_EMITTER_CPU: u32 = 30;
const REMOTE_EMITTER_MEMORY_GIB: u32 = 24;

/// Like `realistic_env_max_load_50_validators_test`, but most of the max load comes from
/// `num_pods` emitter pods. Use it for transactions that one Forge runner cannot sign fast
/// enough: one SLH-DSA-SHA2-128s signature takes tens of milliseconds.
///
/// `account_type` is the key type of the Forge runner traffic, and `remote_account_type` is
/// the same key type as an `aptos-transaction-emitter --account-type` value. The success
/// criteria apply only to the Forge runner traffic. The report also shows the chain-wide
/// rate of committed versions, which includes the load from the pods.
pub(crate) fn realistic_env_max_load_remote_emitters_test(
    duration: Duration,
    num_validators: usize,
    num_pods: usize,
    account_type: AccountType,
    remote_account_type: &'static str,
) -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .add_network_test(wrap_with_realistic_env(
            num_validators,
            RemoteEmittersTest::new(
                num_pods,
                REMOTE_EMITTER_CPU,
                REMOTE_EMITTER_MEMORY_GIB,
                remote_account_type,
                3000,
                // 100 million APT per pod. The emitter budgets the maximum gas per
                // transaction.
                10_000_000_000_000_000,
                Duration::from_secs(180),
                TwoTrafficsTest {
                    inner_traffic: EmitJobRequest::default()
                        .mode(EmitJobMode::MaxLoad {
                            mempool_backlog: 1000,
                        })
                        .init_gas_price_multiplier(20)
                        .account_type(account_type)
                        // A worker signs its whole batch before it submits.
                        .txn_expiration_time_secs(120),
                    inner_success_criteria: SuccessCriteria::new(10),
                },
            ),
        ))
        .with_genesis_helm_config_fn(Arc::new(max_load_50_validators_genesis))
        // Constant-rate traffic for latency. It is lower than the 100 TPS of the other
        // 50-validator tests, because the Forge runner signs it too.
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 20 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE)
                .latency_polling_interval(Duration::from_millis(100))
                .account_type(account_type)
                .txn_expiration_time_secs(120),
        )
        .with_success_criteria(
            SuccessCriteria::new(10)
                .add_no_restarts()
                .add_wait_for_catchup_s((duration.as_secs() / 10).max(60))
                .add_chain_progress(StateProgressThreshold {
                    max_non_epoch_no_progress_secs: 30.0,
                    max_epoch_no_progress_secs: 30.0,
                    max_non_epoch_round_gap: 8,
                    max_epoch_round_gap: 8,
                }),
        )
}

/// The Forge runner's share of the load in a constant-load test with emitter pods. Half of
/// it is the inner traffic, and half is the traffic that measures latency.
const CONST_LOAD_RUNNER_TPS: usize = 20;

/// The default `receiver_max_batch_txns` of the quorum store. A node rejects a config with a
/// block limit under it.
const CONST_LOAD_MIN_BLOCK_TXNS: u64 = 100;

/// The parameters of `realistic_env_const_load_test`, which come from the test name so that
/// one build can run every variant.
#[derive(Clone, Copy, Debug)]
struct ConstLoadTestParams {
    num_validators: usize,
    /// The total rate of user transactions, from the Forge runner and the emitter pods.
    /// `None` is max load.
    tps: Option<usize>,
    account_type: AccountType,
    num_pods: usize,
    /// `(num_top, top_share_pct)`: the first `num_top` validators get `top_share_pct` percent
    /// of the transactions, as on mainnet. `None` spreads them over all validators.
    skew: Option<(usize, usize)>,
    slim_vote_msgs: bool,
    slim_opt_proposal_msgs: bool,
    /// Slim regular proposals, slim round timeouts, quorum store proofs with f+1 signers,
    /// and a block byte limit that counts the certificate of each proof. It also turns on
    /// `slim_vote_msgs` and `slim_opt_proposal_msgs`.
    all_slim: bool,
    /// 0 broadcasts each quorum store proof at once.
    proof_broadcast_delay_ms: u64,
    /// 0 puts no limit on the number of quorum store proofs in a block.
    max_proofs_per_block: usize,
    /// `None` keeps the default limit on the transactions in a proposed block.
    max_block_txns: Option<u64>,
    /// `None` keeps the default round timeout.
    round_initial_timeout_ms: Option<u64>,
    /// Multiplies the quorum store memory and DB quotas, which a receiver keeps for each batch
    /// author. `None` keeps the defaults. With ML-DSA transactions at max load, the default
    /// 300 MB DB quota limits one author to about 5 MB/s of batches.
    qs_quota_multiplier: Option<usize>,
    /// Multiplies every block byte limit: sending, receiving, and the overrides of pipeline
    /// back pressure and chain health back-off. `None` keeps the defaults. With ML-DSA
    /// transactions, the default 3 MiB block holds only about 530 transactions.
    block_bytes_multiplier: Option<u64>,
    /// Multiplies the block output limit of the on-chain execution config. `None` keeps the
    /// default. The limit counts the transaction bytes, so with ML-DSA transactions the
    /// default 4 MiB limit executes only about 500 transactions of a block.
    block_output_multiplier: Option<u64>,
}

impl ConstLoadTestParams {
    /// Parses
    /// `realistic_env_const_load_<validators>_validators_<tps>_tps_<key>_txns_<pods>_pods`.
    /// `<tps>` is a number, or `max` for max load. `<key>` is `ed25519`, `falcon`, `ml_dsa`,
    /// or `slh_dsa`. Only `slh_dsa` at a constant rate can have emitter pods.
    ///
    /// Optional suffixes, in this order, turn on the changes that lower the network traffic:
    /// `_slim` (slim votes), `_slim_proposals` (slim optimistic proposals),
    /// `_all_slim` (replaces the two before it: every slim message, quorum store proofs
    /// with f+1 signers, and certificate bytes in the block byte limit),
    /// `_proof_delay_<ms>ms` (delayed broadcast of quorum store proofs),
    /// `_max_<n>_proofs` (limit on the quorum store proofs in a block),
    /// `_block_<n>_txns` (limit on the transactions in a proposed block),
    /// `_round_timeout_<ms>ms` (initial round timeout),
    /// `_qs_quota_<n>x` (quorum store memory and DB quotas times `<n>`),
    /// `_block_bytes_<n>x` (every block byte limit times `<n>`), and
    /// `_block_output_<n>x` (on-chain block output limit times `<n>`).
    /// The last suffix, `_skew_<n>_validators_<pct>pct`, sends `<pct>` percent of the
    /// transactions to the first `<n>` validators, as on mainnet. It needs 0 pods.
    fn parse(test_name: &str) -> Option<Self> {
        let rest = test_name.strip_prefix("realistic_env_const_load_")?;
        let (rest, skew) = match rest.rsplit_once("_skew_") {
            Some((rest, skew)) => {
                let (num_top, top_share_pct) =
                    skew.strip_suffix("pct")?.split_once("_validators_")?;
                (
                    rest,
                    Some((num_top.parse().ok()?, top_share_pct.parse().ok()?)),
                )
            },
            None => (rest, None),
        };
        let (rest, block_output_multiplier) = match rest.rsplit_once("_block_output_") {
            Some((rest, multiplier)) => {
                let multiplier: u64 = multiplier.strip_suffix('x')?.parse().ok()?;
                if multiplier == 0 {
                    return None;
                }
                (rest, Some(multiplier))
            },
            None => (rest, None),
        };
        let (rest, block_bytes_multiplier) = match rest.rsplit_once("_block_bytes_") {
            Some((rest, multiplier)) => {
                let multiplier: u64 = multiplier.strip_suffix('x')?.parse().ok()?;
                if multiplier == 0 {
                    return None;
                }
                (rest, Some(multiplier))
            },
            None => (rest, None),
        };
        let (rest, qs_quota_multiplier) = match rest.rsplit_once("_qs_quota_") {
            Some((rest, multiplier)) => {
                let multiplier: usize = multiplier.strip_suffix('x')?.parse().ok()?;
                if multiplier == 0 {
                    return None;
                }
                (rest, Some(multiplier))
            },
            None => (rest, None),
        };
        let (rest, round_initial_timeout_ms) = match rest.rsplit_once("_round_timeout_") {
            Some((rest, timeout)) => {
                let timeout_ms: u64 = timeout.strip_suffix("ms")?.parse().ok()?;
                if timeout_ms == 0 {
                    return None;
                }
                (rest, Some(timeout_ms))
            },
            None => (rest, None),
        };
        let (rest, max_block_txns) = match rest.rsplit_once("_block_") {
            Some((rest, max_txns)) => {
                let max_txns: u64 = max_txns.strip_suffix("_txns")?.parse().ok()?;
                // The config sanitizer rejects a block limit under the batch limit.
                if max_txns < CONST_LOAD_MIN_BLOCK_TXNS {
                    return None;
                }
                (rest, Some(max_txns))
            },
            None => (rest, None),
        };
        let (rest, max_proofs_per_block) = match rest.strip_suffix("_proofs") {
            Some(rest) => {
                let (rest, max_proofs) = rest.rsplit_once("_max_")?;
                (rest, max_proofs.parse().ok().filter(|max| *max > 0)?)
            },
            None => (rest, 0),
        };
        let (rest, proof_broadcast_delay_ms) = match rest.rsplit_once("_proof_delay_") {
            Some((rest, delay)) => (rest, delay.strip_suffix("ms")?.parse().ok()?),
            None => (rest, 0),
        };
        let (rest, all_slim) = match rest.strip_suffix("_all_slim") {
            Some(rest) => (rest, true),
            None => (rest, false),
        };
        let (rest, slim_opt_proposal_msgs) = match rest.strip_suffix("_slim_proposals") {
            Some(rest) => (rest, true),
            None => (rest, all_slim),
        };
        let (rest, slim_vote_msgs) = match rest.strip_suffix("_slim") {
            Some(rest) => (rest, true),
            None => (rest, all_slim),
        };
        let (num_validators, rest) = rest.split_once("_validators_")?;
        let (tps, rest) = rest.split_once("_tps_")?;
        let (key, rest) = rest.split_once("_txns_")?;
        let num_pods: usize = rest.strip_suffix("_pods")?.parse().ok()?;
        let account_type = match key {
            "ed25519" => AccountType::Local,
            "falcon" => AccountType::FnDsa512,
            "ml_dsa" => AccountType::MlDsa65,
            "slh_dsa" => AccountType::SlhDsa,
            _ => return None,
        };
        let tps = match tps {
            "max" => None,
            tps => Some(tps.parse().ok()?),
        };
        let params = Self {
            num_validators: num_validators.parse().ok()?,
            tps,
            account_type,
            num_pods,
            skew,
            slim_vote_msgs,
            slim_opt_proposal_msgs,
            all_slim,
            proof_broadcast_delay_ms,
            max_proofs_per_block,
            max_block_txns,
            round_initial_timeout_ms,
            qs_quota_multiplier,
            block_bytes_multiplier,
            block_output_multiplier,
        };
        let valid_skew = match skew {
            None => true,
            Some((num_top, top_share_pct)) => {
                num_pods == 0
                    && num_top > 0
                    && num_top < params.num_validators
                    && top_share_pct > 0
                    && top_share_pct < 100
            },
        };
        let valid = params.num_validators > 0
            && valid_skew
            && match (params.tps, num_pods) {
                (None, 0) => true,
                (None, _) => false,
                (Some(tps), 0) => tps > 0,
                // The pods need a rate of at least 1 TPS each.
                (Some(tps), _) => {
                    matches!(account_type, AccountType::SlhDsa)
                        && tps >= CONST_LOAD_RUNNER_TPS + num_pods
                },
            };
        valid.then_some(params)
    }
}

/// A constant rate of user transactions, for example the rate of mainnet. Use it to measure
/// the network traffic and the latency of a build at a realistic load, not its maximum
/// throughput. The success criteria are loose: this test measures, it does not gate.
///
/// The genesis is the one of the 50-validator max load tests. Without emitter pods, the
/// Forge runner sends all transactions. With emitter pods, the Forge runner sends
/// `CONST_LOAD_RUNNER_TPS` and the pods share the rest.
///
/// At max load, the Forge runner also sends 100 TPS at a higher gas price, as in
/// `realistic_env_max_load_50_validators_test`. Its latency is the headline latency.
fn realistic_env_const_load_test(duration: Duration, params: ConstLoadTestParams) -> ForgeConfig {
    let ConstLoadTestParams {
        num_validators,
        tps,
        account_type,
        num_pods,
        skew,
        slim_vote_msgs,
        slim_opt_proposal_msgs,
        all_slim,
        proof_broadcast_delay_ms,
        max_proofs_per_block,
        max_block_txns,
        round_initial_timeout_ms,
        qs_quota_multiplier,
        block_bytes_multiplier,
        block_output_multiplier,
    } = params;
    // A worker signs its whole batch before it submits, and one SLH-DSA signature takes
    // tens of milliseconds.
    let txn_expiration_time_secs = match account_type {
        AccountType::SlhDsa => 120,
        AccountType::Local
        | AccountType::Keyless
        | AccountType::FnDsa512
        | AccountType::MlDsa65 => 30,
    };
    let const_traffic = |tps: usize| {
        EmitJobRequest::default()
            .mode(EmitJobMode::ConstTps { tps })
            .latency_polling_interval(Duration::from_millis(100))
            .account_type(account_type)
            .txn_expiration_time_secs(txn_expiration_time_secs)
    };

    let (test, emit_job, criteria_tps) = if num_pods == 0 {
        let (inner_traffic, emit_job, criteria_tps) = match tps {
            Some(tps) => (None, const_traffic(tps), tps / 2),
            None => (
                Some((
                    EmitJobRequest::default()
                        .mode(EmitJobMode::MaxLoad {
                            mempool_backlog: 19000,
                        })
                        .init_gas_price_multiplier(20)
                        .account_type(account_type)
                        .txn_expiration_time_secs(txn_expiration_time_secs),
                    SuccessCriteria::new(100),
                )),
                const_traffic(100).gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE),
                50,
            ),
        };
        let test = match (skew, inner_traffic) {
            (Some((num_top, top_share_pct)), inner_traffic) => {
                wrap_with_realistic_env(num_validators, SkewedLoadTest {
                    num_top,
                    top_share_pct,
                    inner_traffic,
                })
            },
            (None, None) => wrap_with_realistic_env(num_validators, PerformanceBenchmark),
            (None, Some((inner_traffic, inner_success_criteria))) => {
                wrap_with_realistic_env(num_validators, TwoTrafficsTest {
                    inner_traffic,
                    inner_success_criteria,
                })
            },
        };
        (test, emit_job, criteria_tps)
    } else {
        let tps = tps.expect("the parser allows emitter pods only at a constant rate");
        let test = RemoteEmittersTest::new(
            num_pods,
            REMOTE_EMITTER_CPU,
            REMOTE_EMITTER_MEMORY_GIB,
            "slh-dsa",
            0,
            // 100 million APT per pod. The emitter budgets the maximum gas per transaction.
            10_000_000_000_000_000,
            Duration::from_secs(180),
            TwoTrafficsTest {
                inner_traffic: const_traffic(CONST_LOAD_RUNNER_TPS / 2),
                inner_success_criteria: SuccessCriteria::new(1),
            },
        )
        .with_target_tps_per_pod((tps - CONST_LOAD_RUNNER_TPS) / num_pods);
        (
            wrap_with_realistic_env(num_validators, test),
            const_traffic(CONST_LOAD_RUNNER_TPS / 2),
            CONST_LOAD_RUNNER_TPS / 4,
        )
    };

    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .add_network_test(test)
        .with_genesis_helm_config_fn(Arc::new(move |helm_values| {
            max_load_50_validators_genesis(helm_values);
            if let Some(multiplier) = block_output_multiplier {
                helm_values["chain"]["on_chain_execution_config"] =
                    serde_yaml::to_value(scaled_block_output_execution_config(multiplier))
                        .expect("must serialize");
            }
        }))
        .with_validator_override_node_config_fn(Arc::new(move |config, _| {
            config.consensus.slim_vote_msgs = slim_vote_msgs;
            config.consensus.slim_opt_proposal_msgs = slim_opt_proposal_msgs;
            config.consensus.slim_proposal_msgs = all_slim;
            config.consensus.slim_round_timeout_msgs = all_slim;
            config.consensus.quorum_store.proof_minority_quorum = all_slim;
            config.consensus.quorum_store.count_proof_certificate_bytes = all_slim;
            config.consensus.quorum_store.proof_broadcast_delay_ms = proof_broadcast_delay_ms;
            config.consensus.quorum_store.max_proofs_per_block = max_proofs_per_block;
            if let Some(max_block_txns) = max_block_txns {
                config.consensus.max_sending_block_txns_after_filtering = max_block_txns;
                config.consensus.max_sending_opt_block_txns_after_filtering = max_block_txns;
            }
            if let Some(round_initial_timeout_ms) = round_initial_timeout_ms {
                config.consensus.round_initial_timeout_ms = round_initial_timeout_ms;
            }
            if let Some(multiplier) = qs_quota_multiplier {
                let quorum_store = &mut config.consensus.quorum_store;
                quorum_store.memory_quota = quorum_store.memory_quota.saturating_mul(multiplier);
                quorum_store.db_quota = quorum_store.db_quota.saturating_mul(multiplier);
            }
            if let Some(multiplier) = block_bytes_multiplier {
                let consensus = &mut config.consensus;
                consensus.max_sending_block_bytes =
                    consensus.max_sending_block_bytes.saturating_mul(multiplier);
                consensus.max_receiving_block_bytes = consensus
                    .max_receiving_block_bytes
                    .saturating_mul(multiplier);
                for values in &mut consensus.pipeline_backpressure {
                    values.max_sending_block_bytes_override = values
                        .max_sending_block_bytes_override
                        .saturating_mul(multiplier);
                }
                for values in &mut consensus.chain_health_backoff {
                    values.max_sending_block_bytes_override = values
                        .max_sending_block_bytes_override
                        .saturating_mul(multiplier);
                }
            }
        }))
        .with_emit_job(emit_job)
        .with_success_criteria(
            // The TPS check applies to the emit job above only.
            SuccessCriteria::new(criteria_tps)
                .add_no_restarts()
                .add_wait_for_catchup_s((duration.as_secs() / 10).max(60))
                .add_chain_progress(StateProgressThreshold {
                    max_non_epoch_no_progress_secs: 60.0,
                    max_epoch_no_progress_secs: 60.0,
                    max_non_epoch_round_gap: 16,
                    max_epoch_round_gap: 16,
                }),
        )
}

pub(crate) fn realistic_env_max_load_encrypted_test(duration: Duration) -> ForgeConfig {
    let num_validators = 5;
    let num_fullnodes = 1;
    let num_pfns = 3;
    let mempool_backlog = 1600;

    let success_criteria = SuccessCriteria::new(15)
        .add_no_restarts()
        .add_wait_for_catchup_s((duration.as_secs() / 10).max(60))
        .add_latency_threshold(5.0, LatencyType::P50)
        .add_latency_threshold(7.0, LatencyType::P70)
        .add_chain_progress(StateProgressThreshold {
            max_non_epoch_no_progress_secs: 20.0,
            max_epoch_no_progress_secs: 20.0,
            max_non_epoch_round_gap: 6,
            max_epoch_round_gap: 6,
        });

    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_fullnodes)
        .with_num_pfns(num_pfns)
        .add_network_test(wrap_with_realistic_env(num_validators, TwoTrafficsTest {
            inner_traffic: EmitJobRequest::default()
                .mode(EmitJobMode::MaxLoad { mempool_backlog })
                .init_gas_price_multiplier(20)
                .encrypt_transactions(true),
            inner_success_criteria: SuccessCriteria::new(300),
        }))
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 300.into();
            helm_values["chain"]["on_chain_consensus_config"] =
                serde_yaml::to_value(OnChainConsensusConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["on_chain_execution_config"] =
                serde_yaml::to_value(OnChainExecutionConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["randomness_config_override"] =
                serde_yaml::to_value(OnChainRandomnessConfig::default_enabled())
                    .expect("must serialize");
            helm_values["chain"]["chunky_dkg_config_override"] =
                serde_yaml::to_value(OnChainChunkyDKGConfig::default_enabled())
                    .expect("must serialize");
            let mut features = Features::default();
            features.enable(FeatureFlag::ENCRYPTED_TRANSACTIONS);
            helm_values["chain"]["initial_features_override"] =
                serde_yaml::to_value(features).expect("must serialize");
        }))
        .with_digest_key_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/digest_key.bin")
        .with_public_parameters_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/pp.bin")
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            config.api.allow_encrypted_txns_submission = true;
            config.consensus.quorum_store.enable_batch_v2_tx = true;
            config.consensus.quorum_store.enable_batch_v2_rx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_tx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_rx = true;
            config.consensus_observer.enable_v2_message_sending = true;
            config.consensus.digest_key_blob_path =
                Some("/opt/aptos/data/trusted-setup/digest_key.bin".into());
            config.consensus.public_parameters_blob_path =
                Some("/opt/aptos/data/trusted-setup/pp.bin".into());
        }))
        .with_fullnode_override_node_config_fn(Arc::new(|config, _| {
            config.api.allow_encrypted_txns_submission = true;
        }))
        .with_pfn_override_node_config_fn(Arc::new(|config, _| {
            config.api.allow_encrypted_txns_submission = true;
        }))
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 100 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE)
                .latency_polling_interval(Duration::from_millis(100)),
        )
        .with_success_criteria(success_criteria)
}

pub(crate) fn realistic_env_max_load_encrypted_mix_test(duration: Duration) -> ForgeConfig {
    let num_validators = 5;
    let num_fullnodes = 1;
    let mempool_backlog = 38000;

    let success_criteria = SuccessCriteria::new(15)
        .add_no_restarts()
        .add_wait_for_catchup_s((duration.as_secs() / 10).max(60))
        .add_latency_threshold(5.0, LatencyType::P50)
        .add_latency_threshold(7.0, LatencyType::P70)
        .add_chain_progress(StateProgressThreshold {
            max_non_epoch_no_progress_secs: 20.0,
            max_epoch_no_progress_secs: 20.0,
            max_non_epoch_round_gap: 6,
            max_epoch_round_gap: 6,
        });

    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_fullnodes)
        .add_network_test(wrap_with_realistic_env(num_validators, TwoTrafficsTest {
            inner_traffic: EmitJobRequest::default()
                .mode(EmitJobMode::MaxLoad { mempool_backlog })
                .init_gas_price_multiplier(20)
                .transaction_mix(vec![
                    (
                        TransactionTypeArg::EncryptedCoinTransfer.materialize_default(),
                        1,
                    ),
                    (TransactionTypeArg::CoinTransfer.materialize_default(), 9),
                ]),
            inner_success_criteria: SuccessCriteria::new(300),
        }))
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 300.into();
            helm_values["chain"]["on_chain_consensus_config"] =
                serde_yaml::to_value(OnChainConsensusConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["on_chain_execution_config"] =
                serde_yaml::to_value(OnChainExecutionConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["randomness_config_override"] =
                serde_yaml::to_value(OnChainRandomnessConfig::default_enabled())
                    .expect("must serialize");
            helm_values["chain"]["chunky_dkg_config_override"] =
                serde_yaml::to_value(OnChainChunkyDKGConfig::default_enabled())
                    .expect("must serialize");
            let mut features = Features::default();
            features.enable(FeatureFlag::ENCRYPTED_TRANSACTIONS);
            helm_values["chain"]["initial_features_override"] =
                serde_yaml::to_value(features).expect("must serialize");
        }))
        .with_digest_key_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/digest_key.bin")
        .with_public_parameters_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/pp.bin")
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            config.api.allow_encrypted_txns_submission = true;
            config.consensus.quorum_store.enable_batch_v2_tx = true;
            config.consensus.quorum_store.enable_batch_v2_rx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_tx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_rx = true;
            config.consensus_observer.enable_v2_message_sending = true;
            config.consensus.digest_key_blob_path =
                Some("/opt/aptos/data/trusted-setup/digest_key.bin".into());
            config.consensus.public_parameters_blob_path =
                Some("/opt/aptos/data/trusted-setup/pp.bin".into());
        }))
        .with_fullnode_override_node_config_fn(Arc::new(|config, _| {
            config.api.allow_encrypted_txns_submission = true;
        }))
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 100 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE)
                .latency_polling_interval(Duration::from_millis(100)),
        )
        .with_success_criteria(success_criteria)
}

/// Asserts that epoch transitions are stable when Chunky DKG and encrypted transactions
/// are both enabled. 20 validators, 1 PFN, 200 TPS of encrypted transfers, with an
/// epoch change every 2 minutes.
pub(crate) fn realistic_env_chunky_dkg_epoch_change_test(duration: Duration) -> ForgeConfig {
    let num_validators = 20;
    let num_vfns = 0;
    let num_pfns = 1;

    let success_criteria = SuccessCriteria::new(150)
        .add_no_restarts()
        .add_wait_for_catchup_s((duration.as_secs() / 10).max(60))
        .add_latency_threshold(5.0, LatencyType::P50)
        .add_latency_threshold(7.0, LatencyType::P70)
        .add_chain_progress(StateProgressThreshold {
            max_non_epoch_no_progress_secs: 20.0,
            max_epoch_no_progress_secs: 20.0,
            max_non_epoch_round_gap: 6,
            max_epoch_round_gap: 6,
        });

    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_vfns)
        .add_network_test(wrap_with_realistic_env(
            num_validators,
            PerformanceBenchmark,
        ))
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 120.into();
            helm_values["chain"]["on_chain_consensus_config"] =
                serde_yaml::to_value(OnChainConsensusConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["on_chain_execution_config"] =
                serde_yaml::to_value(OnChainExecutionConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["randomness_config_override"] =
                serde_yaml::to_value(OnChainRandomnessConfig::default_enabled())
                    .expect("must serialize");
            helm_values["chain"]["chunky_dkg_config_override"] =
                serde_yaml::to_value(OnChainChunkyDKGConfig::default_enabled())
                    .expect("must serialize");
            let mut features = Features::default();
            features.enable(FeatureFlag::ENCRYPTED_TRANSACTIONS);
            helm_values["chain"]["initial_features_override"] =
                serde_yaml::to_value(features).expect("must serialize");
        }))
        .with_digest_key_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/digest_key.bin")
        .with_public_parameters_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/pp.bin")
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            config.base.enable_validator_pfn_connections = true;
            config.api.allow_encrypted_txns_submission = true;
            config.consensus.quorum_store.enable_batch_v2_tx = true;
            config.consensus.quorum_store.enable_batch_v2_rx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_tx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_rx = true;
            config.consensus_observer.enable_v2_message_sending = true;
            config.consensus.digest_key_blob_path =
                Some("/opt/aptos/data/trusted-setup/digest_key.bin".into());
            config.consensus.public_parameters_blob_path =
                Some("/opt/aptos/data/trusted-setup/pp.bin".into());
        }))
        .with_pfn_override_node_config_fn(Arc::new(|config, _| {
            config.base.enable_validator_pfn_connections = true;
            config.api.allow_encrypted_txns_submission = true;
            config.consensus_observer.observer_enabled = true;
            config
                .consensus_observer
                .observer_fallback_progress_threshold_ms = 30_000;
            config
                .consensus_observer
                .observer_fallback_sync_lag_threshold_ms = 45_000;
        }))
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 200 })
                .encrypt_transactions(true)
                .latency_polling_interval(Duration::from_millis(100)),
        )
        .with_success_criteria(success_criteria)
        .with_num_pfns(num_pfns)
}

/// Stresses Chunky DKG and encrypted-transaction load by dropping the working quorum *while a DKG
/// is in flight*, so the epoch transition itself stalls. 20 validators + 1 PFN, 200 TPS of
/// encrypted transfers, epoch change every 5 minutes. Each cycle waits until chunky DKG is in
/// progress, then blackholes a fixed set of 7 validators (> f = 6, so quorum is actually lost) at
/// the network layer for ~4 minutes; the in-flight DKG cannot aggregate and the epoch transition
/// stalls until connectivity is restored, after which the DKG must resume and the chain catch up.
pub(crate) fn realistic_env_chunky_dkg_quorum_loss_test(duration: Duration) -> ForgeConfig {
    let num_validators = 20;
    let num_vfns = 0;
    let num_pfns = 1;

    // With 20 validators, f = 6, so blackholing 7 removes the working quorum.
    let quorum_loss_test = ChunkyDkgQuorumLossTest {
        num_blackholed: 7,
        quorum_loss_secs: 240.0,
    };

    // The chain intentionally halts for ~4 minutes mid-DKG during each quorum-loss phase, so
    // progress checks are relaxed accordingly and we verify recovery (catch-up) rather than
    // continuous progress. No latency thresholds: transactions submitted during a halt commit
    // minutes later.
    let success_criteria = SuccessCriteria::new(10)
        .add_no_restarts()
        .add_wait_for_catchup_s((duration.as_secs() / 5).max(180))
        .add_chain_progress(StateProgressThreshold {
            max_non_epoch_no_progress_secs: 420.0,
            max_epoch_no_progress_secs: 420.0,
            max_non_epoch_round_gap: 100,
            max_epoch_round_gap: 100,
        })
        .allow_errors();

    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_vfns)
        .add_network_test(wrap_with_realistic_env(num_validators, quorum_loss_test))
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 300.into();
            helm_values["chain"]["on_chain_consensus_config"] =
                serde_yaml::to_value(OnChainConsensusConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["on_chain_execution_config"] =
                serde_yaml::to_value(OnChainExecutionConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["randomness_config_override"] =
                serde_yaml::to_value(OnChainRandomnessConfig::default_enabled())
                    .expect("must serialize");
            helm_values["chain"]["chunky_dkg_config_override"] =
                serde_yaml::to_value(OnChainChunkyDKGConfig::default_enabled())
                    .expect("must serialize");
            let mut features = Features::default();
            features.enable(FeatureFlag::ENCRYPTED_TRANSACTIONS);
            helm_values["chain"]["initial_features_override"] =
                serde_yaml::to_value(features).expect("must serialize");
        }))
        .with_digest_key_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/digest_key.bin")
        .with_public_parameters_blob_url("https://github.com/aptos-labs/aptos-networks/raw/8cfc400bc1e42a232b5b36cde779a5b71d4d275b/devnet/pp.bin")
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            // Required so the test can toggle the network::send/recv failpoints that blackhole
            // validators during the quorum-loss phases.
            config.api.failpoints_enabled = true;
            config.base.enable_validator_pfn_connections = true;
            config.api.allow_encrypted_txns_submission = true;
            config.consensus.quorum_store.enable_batch_v2_tx = true;
            config.consensus.quorum_store.enable_batch_v2_rx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_tx = true;
            config.consensus.quorum_store.enable_opt_qs_v2_payload_rx = true;
            config.consensus_observer.enable_v2_message_sending = true;
            config.consensus.digest_key_blob_path =
                Some("/opt/aptos/data/trusted-setup/digest_key.bin".into());
            config.consensus.public_parameters_blob_path =
                Some("/opt/aptos/data/trusted-setup/pp.bin".into());
        }))
        .with_pfn_override_node_config_fn(Arc::new(|config, _| {
            config.base.enable_validator_pfn_connections = true;
            config.api.allow_encrypted_txns_submission = true;
            config.consensus_observer.observer_enabled = true;
            config
                .consensus_observer
                .observer_fallback_progress_threshold_ms = 30_000;
            config
                .consensus_observer
                .observer_fallback_sync_lag_threshold_ms = 45_000;
        }))
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 200 })
                .encrypt_transactions(true)
                .latency_polling_interval(Duration::from_millis(100)),
        )
        .with_success_criteria(success_criteria)
        .with_num_pfns(num_pfns)
}

/// Load test with 100% randomness-consuming transactions.
pub(crate) fn realistic_env_max_load_randomness_test(duration: Duration) -> ForgeConfig {
    realistic_env_max_load_randomness_inner(
        duration,
        EmitJobRequest::default()
            .mode(EmitJobMode::MaxLoad {
                mempool_backlog: 38000,
            })
            .init_gas_price_multiplier(20)
            .transaction_type(TransactionType::CallCustomModules {
                entry_point: Box::new(EntryPoints::DiceRoll),
                num_modules: 1,
                use_account_pool: false,
            }),
    )
}

/// Load test with 1:100 randomness-to-regular transaction ratio.
/// Most blocks will have no randomness txns (has_rand_txns_fut = false),
/// but occasional blocks will, exercising both the aggregation and skip paths.
pub(crate) fn realistic_env_max_load_randomness_mixed_test(duration: Duration) -> ForgeConfig {
    realistic_env_max_load_randomness_inner(
        duration,
        EmitJobRequest::default()
            .mode(EmitJobMode::MaxLoad {
                mempool_backlog: 38000,
            })
            .init_gas_price_multiplier(20)
            .transaction_mix(vec![
                (
                    TransactionType::CallCustomModules {
                        entry_point: Box::new(EntryPoints::DiceRoll),
                        num_modules: 1,
                        use_account_pool: false,
                    },
                    1,
                ),
                (TransactionType::default(), 100),
            ]),
    )
}

/// Shared implementation for randomness load tests. Matches realistic_env_max_load_test
/// parameters exactly, except for randomness enablement and transaction type.
fn realistic_env_max_load_randomness_inner(
    duration: Duration,
    inner_traffic: EmitJobRequest,
) -> ForgeConfig {
    let num_validators = 7;
    let num_vfns = 0;
    let num_pfns = 3;

    let duration_secs = duration.as_secs();
    let long_running = duration_secs >= 2400;

    let resource_override = if long_running {
        NodeResourceOverride {
            storage_gib: Some(1000),
            ..NodeResourceOverride::default()
        }
    } else {
        NodeResourceOverride::default()
    };

    let mut success_criteria = SuccessCriteria::new(85)
        .add_system_metrics_threshold(SystemMetricsThreshold::new(
            MetricsThreshold::new(25.0, 15),
            MetricsThreshold::new_gb(16.0 + 8.0 * (duration_secs as f64 / 3600.0), 20),
        ))
        .add_no_restarts()
        .add_wait_for_catchup_s((duration.as_secs() / 10).max(60))
        .add_latency_threshold(3.6, LatencyType::P50)
        .add_latency_threshold(4.8, LatencyType::P70)
        .add_chain_progress(StateProgressThreshold {
            max_non_epoch_no_progress_secs: 15.0,
            max_epoch_no_progress_secs: 16.0,
            max_non_epoch_round_gap: 4,
            max_epoch_round_gap: 4,
        })
        .add_latency_breakdown_threshold(LatencyBreakdownThreshold::new_with_breach_pct(
            vec![
                (LatencyBreakdownSlice::MempoolToBlockCreation, 0.35 + 3.25),
                (LatencyBreakdownSlice::ConsensusProposalToOrdered, 0.85),
                (LatencyBreakdownSlice::ConsensusOrderedToCommit, 1.0),
            ],
            5,
        ));

    if !long_running && ENABLE_FULLNODE_FAILURE_TEST {
        success_criteria = success_criteria.add_no_fullnode_failures();
    }

    let inner_success_tps = if long_running { 11000 } else { 10000 };

    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_vfns)
        .add_network_test(wrap_with_realistic_env(num_validators, TwoTrafficsTest {
            inner_traffic,
            inner_success_criteria: SuccessCriteria::new(inner_success_tps),
        }))
        .with_genesis_helm_config_fn(Arc::new(move |helm_values| {
            helm_values["chain"]["epoch_duration_secs"] =
                (if long_running { 600 } else { 300 }).into();
            helm_values["chain"]["on_chain_consensus_config"] =
                serde_yaml::to_value(OnChainConsensusConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["on_chain_execution_config"] =
                serde_yaml::to_value(OnChainExecutionConfig::default_for_genesis())
                    .expect("must serialize");
            helm_values["chain"]["randomness_config_override"] =
                serde_yaml::to_value(OnChainRandomnessConfig::default_enabled())
                    .expect("must serialize");
        }))
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            config.base.enable_validator_pfn_connections = true;
        }))
        .with_fullnode_override_node_config_fn(Arc::new(|config, _| {
            config
                .consensus_observer
                .observer_fallback_progress_threshold_ms = 30_000;
            config
                .consensus_observer
                .observer_fallback_sync_lag_threshold_ms = 45_000;
        }))
        .with_pfn_override_node_config_fn(Arc::new(|config, _| {
            config.base.enable_validator_pfn_connections = true;
            config.consensus_observer.observer_enabled = true;
            config
                .consensus_observer
                .observer_fallback_progress_threshold_ms = 30_000;
            config
                .consensus_observer
                .observer_fallback_sync_lag_threshold_ms = 45_000;
        }))
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 100 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE)
                .latency_polling_interval(Duration::from_millis(100)),
        )
        .with_success_criteria(success_criteria)
        .with_validator_resource_override(resource_override)
        .with_fullnode_resource_override(resource_override)
        .with_num_pfns(num_pfns)
}

pub(crate) fn realistic_network_tuned_for_throughput_test() -> ForgeConfig {
    // THE MOST COMMONLY USED TUNE-ABLES:
    const USE_CRAZY_MACHINES: bool = false;
    const ENABLE_VFNS: bool = true;
    const VALIDATOR_COUNT: usize = 12;

    // Config is based on these values. The target TPS should be a slight overestimate of
    // the actual throughput to be able to have reasonable queueing but also so throughput
    // will improve as performance improves.
    // Overestimate: causes mempool and/or batch queueing. Underestimate: not enough txns in blocks.
    const TARGET_TPS: usize = 15_000;
    // Overestimate: causes blocks to be too small. Underestimate: causes blocks that are too large.
    // Ideally, want the block size to take 200-250ms of execution time to match broadcast RTT.
    const MAX_TXNS_PER_BLOCK: usize = 3500;
    // Overestimate: causes batch queueing. Underestimate: not enough txns in quorum store.
    // This is validator latency, minus mempool queueing time.
    const VN_LATENCY_S: f64 = 2.5;
    // Overestimate: causes mempool queueing. Underestimate: not enough txns incoming.
    const VFN_LATENCY_S: f64 = 4.0;

    let mut forge_config = ForgeConfig::default()
            .with_initial_validator_count(NonZeroUsize::new(VALIDATOR_COUNT).unwrap())
            .add_network_test(MultiRegionNetworkEmulationTest::mainnet_calibrated_for_validator_count(VALIDATOR_COUNT))
            .with_emit_job(EmitJobRequest::default().mode(EmitJobMode::MaxLoad {
                mempool_backlog: (TARGET_TPS as f64 * VFN_LATENCY_S) as usize,
            }))
            .with_validator_override_node_config_fn(Arc::new(|config, _| {
                // Increase the state sync chunk sizes (consensus blocks are much larger than 1k)
                optimize_state_sync_for_throughput(config, 15_000);

                optimize_for_maximum_throughput(config, TARGET_TPS, MAX_TXNS_PER_BLOCK, VN_LATENCY_S);

                // Other consensus / Quroum store configs
                config.consensus.quorum_store_pull_timeout_ms = 200;

                // Experimental storage optimizations
                config.storage.rocksdb_configs.enable_storage_sharding = true;

                // Increase the concurrency level
                if USE_CRAZY_MACHINES {
                    config.execution.concurrency_level = 48;
                }
            }))
            .with_genesis_helm_config_fn(Arc::new(move |helm_values| {
                let mut on_chain_execution_config = OnChainExecutionConfig::default_for_genesis();
                // Need to update if the default changes
                match &mut on_chain_execution_config {
                    OnChainExecutionConfig::Missing
                    | OnChainExecutionConfig::V1(_)
                    | OnChainExecutionConfig::V2(_)
                    | OnChainExecutionConfig::V3(_) => {
                        unreachable!("Unexpected on-chain execution config type, if OnChainExecutionConfig::default_for_genesis() has been updated, this test must be updated too.")
                    }
                    OnChainExecutionConfig::V4(config_v4) => {
                        config_v4.block_gas_limit_type = BlockGasLimitType::NoLimit;
                        config_v4.transaction_shuffler_type = TransactionShufflerType::UseCaseAware {
                            sender_spread_factor: 256,
                            platform_use_case_spread_factor: 0,
                            user_use_case_spread_factor: 0,
                        };
                    }
                    OnChainExecutionConfig::V5(config_v5) => {
                        config_v5.block_gas_limit_type = BlockGasLimitType::NoLimit;
                        config_v5.transaction_shuffler_type = TransactionShufflerType::UseCaseAware {
                            sender_spread_factor: 256,
                            platform_use_case_spread_factor: 0,
                            user_use_case_spread_factor: 0,
                        };
                    }
                    OnChainExecutionConfig::V6(config_v6) => {
                        config_v6.block_gas_limit_type = BlockGasLimitType::NoLimit;
                        config_v6.transaction_shuffler_type = TransactionShufflerType::UseCaseAware {
                            sender_spread_factor: 256,
                            platform_use_case_spread_factor: 0,
                            user_use_case_spread_factor: 0,
                        };
                    },
                    OnChainExecutionConfig::V7(config_v7) => {
                        config_v7.block_gas_limit_type = BlockGasLimitType::NoLimit;
                        config_v7.transaction_shuffler_type = TransactionShufflerType::UseCaseAware {
                            sender_spread_factor: 256,
                            platform_use_case_spread_factor: 0,
                            user_use_case_spread_factor: 0,
                        };
                    }
                }
                helm_values["chain"]["on_chain_execution_config"] =
                    serde_yaml::to_value(on_chain_execution_config).expect("must serialize");
            }));

    if ENABLE_VFNS {
        forge_config = forge_config
            .with_initial_fullnode_count(VALIDATOR_COUNT)
            .with_fullnode_override_node_config_fn(Arc::new(|config, _| {
                // Increase the state sync chunk sizes (consensus blocks are much larger than 1k)
                optimize_state_sync_for_throughput(config, 15_000);

                // Experimental storage optimizations
                config.storage.rocksdb_configs.enable_storage_sharding = true;

                // Increase the concurrency level
                if USE_CRAZY_MACHINES {
                    config.execution.concurrency_level = 48;
                }
            }));
    }

    if USE_CRAZY_MACHINES {
        forge_config = forge_config
            .with_validator_resource_override(NodeResourceOverride {
                cpu_cores: Some(58),
                memory_gib: Some(200),
                storage_gib: Some(500), // assuming we're using these large marchines for long-running or expensive tests which need more disk
            })
            .with_fullnode_resource_override(NodeResourceOverride {
                cpu_cores: Some(58),
                memory_gib: Some(200),
                storage_gib: Some(500),
            })
            .with_success_criteria(
                SuccessCriteria::new(25000)
                    .add_no_restarts()
                    /* This test runs at high load, so we need more catchup time */
                    .add_wait_for_catchup_s(120),
                /* Doesn't work without event indices
                .add_chain_progress(RELIABLE_PROGRESS_THRESHOLD.clone()),
                 */
            );
    } else {
        forge_config = forge_config.with_success_criteria(
            SuccessCriteria::new(11000)
                .add_no_restarts()
                /* This test runs at high load, so we need more catchup time */
                .add_wait_for_catchup_s(120),
            /* Doesn't work without event indices
                .add_chain_progress(RELIABLE_PROGRESS_THRESHOLD.clone()),
            */
        );
    }

    forge_config
}

pub fn wrap_with_realistic_env<T: NetworkTest + 'static>(
    num_validators: usize,
    test: T,
) -> CompositeNetworkTest {
    CompositeNetworkTest::new(
        MultiRegionNetworkEmulationTest::mainnet_calibrated_for_validator_count(num_validators),
        test,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_const_load_test_names() {
        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods",
        )
        .unwrap();
        assert_eq!(params.num_validators, 80);
        assert_eq!(params.tps, Some(200));
        assert!(matches!(params.account_type, AccountType::FnDsa512));
        assert_eq!(params.num_pods, 0);
        assert_eq!(params.skew, None);
        assert!(!params.slim_vote_msgs);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_50_validators_max_tps_falcon_txns_0_pods_all_slim_proof_delay_1000ms_max_20_proofs_skew_2_validators_73pct",
        )
        .unwrap();
        assert_eq!(params.num_validators, 50);
        assert_eq!(params.tps, None);
        assert_eq!(params.skew, Some((2, 73)));
        assert!(params.all_slim);
        assert_eq!(params.proof_broadcast_delay_ms, 1000);
        assert_eq!(params.max_proofs_per_block, 20);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_50_validators_200_tps_ed25519_txns_0_pods_skew_2_validators_73pct",
        )
        .unwrap();
        assert_eq!(params.tps, Some(200));
        assert_eq!(params.skew, Some((2, 73)));
        assert!(!params.all_slim);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_50_validators_200_tps_ml_dsa_txns_0_pods_all_slim_proof_delay_1000ms_max_20_proofs_skew_2_validators_73pct",
        )
        .unwrap();
        assert!(matches!(params.account_type, AccountType::MlDsa65));
        assert_eq!(params.tps, Some(200));
        assert_eq!(params.skew, Some((2, 73)));
        assert!(params.all_slim);
        assert_eq!(params.qs_quota_multiplier, None);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_50_validators_max_tps_ml_dsa_txns_0_pods_all_slim_proof_delay_1000ms_max_20_proofs_qs_quota_10x_skew_2_validators_73pct",
        )
        .unwrap();
        assert_eq!(params.tps, None);
        assert_eq!(params.max_proofs_per_block, 20);
        assert_eq!(params.qs_quota_multiplier, Some(10));
        assert_eq!(params.block_bytes_multiplier, None);
        assert_eq!(params.skew, Some((2, 73)));

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_50_validators_max_tps_ml_dsa_txns_0_pods_all_slim_proof_delay_1000ms_max_80_proofs_qs_quota_10x_block_bytes_4x_skew_2_validators_73pct",
        )
        .unwrap();
        assert_eq!(params.max_proofs_per_block, 80);
        assert_eq!(params.max_block_txns, None);
        assert_eq!(params.qs_quota_multiplier, Some(10));
        assert_eq!(params.block_bytes_multiplier, Some(4));
        assert_eq!(params.block_output_multiplier, None);
        assert_eq!(params.skew, Some((2, 73)));

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_50_validators_max_tps_ml_dsa_txns_0_pods_all_slim_proof_delay_1000ms_max_80_proofs_qs_quota_10x_block_bytes_4x_block_output_4x_skew_2_validators_73pct",
        )
        .unwrap();
        assert_eq!(params.max_proofs_per_block, 80);
        assert_eq!(params.qs_quota_multiplier, Some(10));
        assert_eq!(params.block_bytes_multiplier, Some(4));
        assert_eq!(params.block_output_multiplier, Some(4));
        assert_eq!(params.skew, Some((2, 73)));

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_output_2x",
        )
        .unwrap();
        assert_eq!(params.block_bytes_multiplier, None);
        assert_eq!(params.block_output_multiplier, Some(2));

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_round_timeout_1500ms_qs_quota_2x",
        )
        .unwrap();
        assert_eq!(params.round_initial_timeout_ms, Some(1500));
        assert_eq!(params.qs_quota_multiplier, Some(2));

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_2_pods_slim",
        )
        .unwrap();
        assert!(matches!(params.account_type, AccountType::SlhDsa));
        assert_eq!(params.num_pods, 2);
        assert!(params.slim_vote_msgs);
        assert!(!params.slim_opt_proposal_msgs);
        assert_eq!(params.proof_broadcast_delay_ms, 0);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_2_pods_slim_slim_proposals_proof_delay_2000ms",
        )
        .unwrap();
        assert_eq!(params.num_pods, 2);
        assert!(params.slim_vote_msgs);
        assert!(params.slim_opt_proposal_msgs);
        assert_eq!(params.proof_broadcast_delay_ms, 2000);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_proof_delay_500ms",
        )
        .unwrap();
        assert!(!params.slim_vote_msgs);
        assert!(!params.slim_opt_proposal_msgs);
        assert_eq!(params.proof_broadcast_delay_ms, 500);
        assert_eq!(params.max_proofs_per_block, 0);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_2_pods_slim_slim_proposals_proof_delay_2000ms_max_10_proofs",
        )
        .unwrap();
        assert!(params.slim_vote_msgs);
        assert!(params.slim_opt_proposal_msgs);
        assert!(!params.all_slim);
        assert_eq!(params.proof_broadcast_delay_ms, 2000);
        assert_eq!(params.max_proofs_per_block, 10);
        assert_eq!(params.round_initial_timeout_ms, None);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_all_slim_proof_delay_1000ms_max_20_proofs",
        )
        .unwrap();
        assert!(params.all_slim);
        assert!(params.slim_vote_msgs);
        assert!(params.slim_opt_proposal_msgs);
        assert_eq!(params.proof_broadcast_delay_ms, 1000);
        assert_eq!(params.max_proofs_per_block, 20);

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_20_pods_all_slim_proof_delay_1000ms_max_20_proofs_round_timeout_2000ms",
        )
        .unwrap();
        assert!(params.all_slim);
        assert!(params.slim_vote_msgs);
        assert!(params.slim_opt_proposal_msgs);
        assert_eq!(params.num_pods, 20);
        assert_eq!(params.proof_broadcast_delay_ms, 1000);
        assert_eq!(params.max_proofs_per_block, 20);
        assert_eq!(params.max_block_txns, None);
        assert_eq!(params.round_initial_timeout_ms, Some(2000));

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_2_pods_slim_max_10_proofs_round_timeout_1500ms",
        )
        .unwrap();
        assert!(params.slim_vote_msgs);
        assert_eq!(params.max_proofs_per_block, 10);
        assert_eq!(params.max_block_txns, None);
        assert_eq!(params.round_initial_timeout_ms, Some(1500));

        let params = ConstLoadTestParams::parse(
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_2_pods_block_100_txns_round_timeout_1500ms",
        )
        .unwrap();
        assert!(!params.slim_vote_msgs);
        assert_eq!(params.num_pods, 2);
        assert_eq!(params.max_proofs_per_block, 0);
        assert_eq!(params.max_block_txns, Some(100));
        assert_eq!(params.round_initial_timeout_ms, Some(1500));

        for bad_name in [
            // A block must fit the largest batch.
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_99_txns",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_round_timeout_1500ms_block_100_txns",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_round_timeout_0ms",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_round_timeout_1500",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_max_0_proofs",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_max_10_proofs_slim",
            // The suffixes have a fixed order.
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_slim_proposals_slim",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_proof_delay_500",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_qs_quota_10x_round_timeout_1500ms",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_qs_quota_0x",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_qs_quota_10",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_bytes_4x_qs_quota_10x",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_bytes_0x",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_bytes_4",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_output_4x_block_bytes_4x",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_output_0x",
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods_block_output_4",
            // Only SLH-DSA transactions can have emitter pods.
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_2_pods",
            // The pods get no load.
            "realistic_env_const_load_80_validators_20_tps_slh_dsa_txns_2_pods",
            "realistic_env_const_load_80_validators_200_tps_rsa_txns_0_pods",
            "realistic_env_const_load_0_validators_200_tps_falcon_txns_0_pods",
            "realistic_env_max_load_50_validators",
            // Max load cannot use emitter pods.
            "realistic_env_const_load_80_validators_max_tps_slh_dsa_txns_2_pods",
            // The skew needs top validators, other validators, and a share between them.
            "realistic_env_const_load_50_validators_200_tps_falcon_txns_0_pods_skew_0_validators_73pct",
            "realistic_env_const_load_50_validators_200_tps_falcon_txns_0_pods_skew_50_validators_73pct",
            "realistic_env_const_load_50_validators_200_tps_falcon_txns_0_pods_skew_2_validators_100pct",
            "realistic_env_const_load_50_validators_200_tps_falcon_txns_0_pods_skew_2_validators_73",
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_2_pods_skew_2_validators_73pct",
            // The skew is the last suffix.
            "realistic_env_const_load_50_validators_200_tps_falcon_txns_0_pods_skew_2_validators_73pct_all_slim",
        ] {
            assert!(ConstLoadTestParams::parse(bad_name).is_none(), "{bad_name}");
        }

        // The whole test builds for every run shape.
        for name in [
            "realistic_env_const_load_80_validators_200_tps_falcon_txns_0_pods",
            "realistic_env_const_load_80_validators_200_tps_slh_dsa_txns_2_pods",
            "realistic_env_const_load_50_validators_max_tps_falcon_txns_0_pods",
            "realistic_env_const_load_50_validators_200_tps_falcon_txns_0_pods_skew_2_validators_73pct",
            "realistic_env_const_load_50_validators_max_tps_falcon_txns_0_pods_skew_2_validators_73pct",
            "realistic_env_const_load_50_validators_max_tps_ml_dsa_txns_0_pods_all_slim_proof_delay_1000ms_max_20_proofs_qs_quota_10x_skew_2_validators_73pct",
            "realistic_env_const_load_50_validators_max_tps_ml_dsa_txns_0_pods_all_slim_proof_delay_1000ms_max_80_proofs_qs_quota_10x_block_bytes_4x_skew_2_validators_73pct",
            "realistic_env_const_load_50_validators_max_tps_ml_dsa_txns_0_pods_all_slim_proof_delay_1000ms_max_80_proofs_qs_quota_10x_block_bytes_4x_block_output_4x_skew_2_validators_73pct",
        ] {
            let params = ConstLoadTestParams::parse(name).unwrap();
            realistic_env_const_load_test(Duration::from_secs(600), params);
        }
    }

    #[test]
    fn scales_block_output_limit() {
        let default_limit = OnChainExecutionConfig::default_for_genesis()
            .block_gas_limit_type()
            .block_output_limit()
            .expect("the default config has a block output limit");
        let scaled_config = scaled_block_output_execution_config(4);
        assert_eq!(
            scaled_config.block_gas_limit_type().block_output_limit(),
            Some(default_limit * 4)
        );
        assert_eq!(
            scaled_config.block_gas_limit_type().block_gas_limit(),
            OnChainExecutionConfig::default_for_genesis()
                .block_gas_limit_type()
                .block_gas_limit()
        );
    }
}
