// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{
    db::large_db_simple_test,
    land_blocking::set_compatibility_test_features,
    realistic_environment::max_load_50_validators_genesis,
    realistic_workloads::{
        individual_workload_tests, mainnet_like_simulation_test, workload_mix_test,
        workload_vs_perf_benchmark,
    },
    state_sync::{
        state_sync_config_apply_transaction_outputs, state_sync_config_execute_transactions,
    },
};
use anyhow::Result;
use aptos_cached_packages::aptos_stdlib;
use aptos_config::config::{ConsensusConfig, MempoolConfig, NodeConfig};
use aptos_forge::{
    args::TransactionTypeArg,
    emitter::NumAccountsMode,
    success_criteria::{
        LatencyType, MetricsThreshold, StateProgressThreshold, SuccessCriteria,
        SystemMetricsThreshold,
    },
    AdminContext, AdminTest, AptosContext, AptosTest, EmitJobMode, EmitJobRequest, ForgeConfig,
    NetworkContext, NetworkContextSynchronizer, NetworkTest, NodeResourceOverride, SwarmExt, Test,
    WorkflowProgress,
};
use aptos_logger::info;
use aptos_rest_client::Client as RestClient;
use aptos_sdk::{
    move_types::account_address::AccountAddress,
    types::on_chain_config::{BlockGasLimitType, OnChainConsensusConfig, OnChainExecutionConfig},
};
use aptos_testcases::{
    self,
    consensus_reliability_tests::ChangingWorkingQuorumTest,
    forge_setup_test::ForgeSetupTest,
    framework_upgrade::FrameworkUpgrade,
    fullnode_reboot_stress_test::FullNodeRebootStressTest,
    generate_traffic,
    load_vs_perf_benchmark::{BackgroundTraffic, LoadVsPerfBenchmark, Workloads},
    modifiers::CpuChaosTest,
    multi_region_network_test::MultiRegionNetworkEmulationTest,
    network_bandwidth_test::NetworkBandwidthTest,
    network_loss_test::NetworkLossTest,
    network_partition_test::NetworkPartitionTest,
    performance_test::PerformanceBenchmark,
    quorum_store_onchain_enable_test::QuorumStoreOnChainEnableTest,
    reconfiguration_test::ReconfigurationTest,
    three_region_simulation_test::ThreeRegionSameCloudSimulationTest,
    twin_validator_test::TwinValidatorTest,
    two_traffics_test::TwoTrafficsTest,
    validator_join_leave_test::ValidatorJoinLeaveTest,
    validator_reboot_stress_test::ValidatorRebootStressTest,
    CompositeNetworkTest,
};
use async_trait::async_trait;
use futures::{stream::FuturesUnordered, StreamExt as _};
use once_cell::sync::Lazy;
use std::{
    self, env,
    num::NonZeroUsize,
    ops::DerefMut as _,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};
use tokio::{runtime::Runtime, select};
use url::Url;

pub fn get_ungrouped_test(test_name: &str, duration: Duration) -> Option<ForgeConfig> {
    // Otherwise, check the test name against the ungrouped test suites
    match test_name {
        // Consensus
        "consensus_only_realistic_env_max_tps" => Some(run_consensus_only_realistic_env_max_tps()),
        "different_node_speed_and_reliability_test" => {
            Some(different_node_speed_and_reliability_test())
        },
        "quorum_store_reconfig_enable_test" => Some(quorum_store_reconfig_enable_test()),
        "epoch_changer_performance" => Some(epoch_changer_performance()),
        "changing_working_quorum_test" => Some(changing_working_quorum_test()),
        "simple_it_40_bls_ceiling" => Some(simple_it_capacity(None, 0, TransferProfile::Default)),
        "simple_it_40_ceiling" => Some(simple_it_capacity(Some(8), 0, TransferProfile::Default)),
        "simple_it_40_bls_rotation" => Some(simple_it_capacity(None, 13, TransferProfile::Default)),
        "simple_it_40_rotation" => Some(simple_it_capacity(Some(8), 13, TransferProfile::Default)),
        "simple_it_40_bls_rotation_4k" => {
            Some(simple_it_capacity(None, 13, TransferProfile::LargerOutputs))
        },
        "simple_it_40_rotation_4k" => Some(simple_it_capacity(
            Some(8),
            13,
            TransferProfile::LargerOutputs,
        )),
        "simple_it_40_bls_rotation_4k_two_peers" => Some(simple_it_capacity(
            None,
            13,
            TransferProfile::LargerOutputsTwoPeers,
        )),
        "simple_it_40_rotation_4k_two_peers" => Some(simple_it_capacity(
            Some(8),
            13,
            TransferProfile::LargerOutputsTwoPeers,
        )),
        "simple_it_40_bls_healthy" => Some(simple_it_suite(None, 0, true)),
        "simple_it_40_bls" => Some(simple_it_suite(None, 13, true)),
        "simple_it_40" => Some(simple_it_suite(Some(8), 13, true)),
        "simple_it_40_no_opt" => Some(simple_it_suite(Some(8), 13, false)),
        "simple_it_40_healthy" => Some(simple_it_suite(Some(8), 0, true)),
        "simple_it_40_16" => Some(simple_it_suite(Some(16), 13, true)),
        "pq_slim_buffer_2" => Some(pq_slim_buffer_test(2, false)),
        "pq_slim_buffer_30" => Some(pq_slim_buffer_test(30, false)),
        "pq_slim_paced_falcon_2" => Some(pq_slim_cadence_test(true)),
        "pq_slim_egress_bls_2" => Some(pq_slim_cadence_test(false)),
        "pq_slim_max_load_2" => Some(pq_slim_max_load_test(false, None)),
        "pq_slim_paced_max_load_falcon_2" => Some(pq_slim_max_load_test(true, None)),
        "pq_slim_paced_max_load_falcon_2_block_6000" => {
            Some(pq_slim_max_load_test(true, Some(6_000)))
        },
        "pq_slim_paced_max_load_falcon_2_block_6000_proof_delay_500ms" => {
            Some(pq_slim_delayed_proof_test(true))
        },
        "pq_slim_paced_max_load_falcon_2_block_6000_proof_delay_500ms_no_execution_limits" => {
            Some(pq_slim_no_execution_limits_test(true))
        },
        "pq_slim_paced_falcon_immediate_qs_vote" => Some(pq_slim_qs_vote_test(true, 0)),
        "pq_slim_unpaced_wots" => Some(pq_slim_qs_vote_test(false, 0)),
        "pq_slim_paced_wots" => Some(pq_slim_qs_vote_test(true, 0)),
        "pq_slim_unpaced_falcon_immediate_qs_vote" => Some(pq_slim_qs_vote_test(false, 0)),
        "pq_slim_paced_falcon_delayed_qs_vote_750ms" => Some(pq_slim_qs_vote_test(true, 750)),
        "pq_slim_paced_falcon_delayed_qs_vote" => Some(pq_slim_qs_vote_test(true, 1_500)),
        "changing_working_quorum_test_high_load" => Some(changing_working_quorum_test_high_load()),
        // not scheduled on continuous
        "load_vs_perf_benchmark" => Some(load_vs_perf_benchmark()),
        // maximizing number of rounds and epochs within a given time, to stress test consensus
        // so using small constant traffic, small blocks and fast rounds, and short epochs.
        // reusing changing_working_quorum_test just for invariants/asserts, but with max_down_nodes = 0.
        "consensus_stress_test" => Some(consensus_stress_test()),
        // not scheduled on continuous
        "large_test_only_few_nodes_down" => Some(large_test_only_few_nodes_down()),
        // single cluster test
        "single_cluster_test" => Some(single_cluster_test(duration, 7, 5)),

        // System tests
        "gather_metrics" => Some(gather_metrics()),
        "setup_test" => Some(setup_test()),
        "config" => Some(reconfiguration_test()),

        // Db
        "large_db_simple_test" => Some(large_db_simple_test()),

        // Network tests
        "network_bandwidth" => Some(network_bandwidth()),
        "network_partition" => Some(network_partition()),
        "twin_validator_test" => Some(twin_validator_test()),
        "validator_reboot_stress_test" => Some(validator_reboot_stress_test()),
        "validators_join_and_leave" => Some(validators_join_and_leave()),
        "single_vfn_perf" => Some(single_vfn_perf()),
        "fullnode_reboot_stress_test" => Some(fullnode_reboot_stress_test()),

        // Workloads
        "account_creation" | "nft_mint" | "publishing" | "module_loading"
        | "write_new_resource" => Some(individual_workload_tests(test_name.into())),
        "mainnet_like_simulation_test" => Some(mainnet_like_simulation_test()),
        "workload_mix" => Some(workload_mix_test()),
        "workload_vs_perf_benchmark" => Some(workload_vs_perf_benchmark()),
        _ => None,
    }
}

// common metrics thresholds:
pub static SYSTEM_12_CORES_5GB_THRESHOLD: Lazy<SystemMetricsThreshold> = Lazy::new(|| {
    SystemMetricsThreshold::new(
        // Check that we don't use more than 12 CPU cores for 30% of the time.
        MetricsThreshold::new(12.0, 30),
        // Check that we don't use more than 5 GB of memory for 30% of the time.
        MetricsThreshold::new_gb(5.0, 30),
    )
});
pub static SYSTEM_12_CORES_10GB_THRESHOLD: Lazy<SystemMetricsThreshold> = Lazy::new(|| {
    SystemMetricsThreshold::new(
        // Check that we don't use more than 12 CPU cores for 30% of the time.
        MetricsThreshold::new(12.0, 30),
        // Check that we don't use more than 10 GB of memory for 30% of the time.
        MetricsThreshold::new_gb(10.0, 30),
    )
});

pub static RELIABLE_PROGRESS_THRESHOLD: Lazy<StateProgressThreshold> =
    Lazy::new(|| StateProgressThreshold {
        max_non_epoch_no_progress_secs: 10.0,
        max_epoch_no_progress_secs: 10.0,
        max_non_epoch_round_gap: 4,
        max_epoch_round_gap: 4,
    });

pub static PROGRESS_THRESHOLD_20_6: Lazy<StateProgressThreshold> =
    Lazy::new(|| StateProgressThreshold {
        max_non_epoch_no_progress_secs: 20.0,
        max_epoch_no_progress_secs: 20.0,
        max_non_epoch_round_gap: 6,
        max_epoch_round_gap: 6,
    });

pub static RELIABLE_REAL_ENV_PROGRESS_THRESHOLD: Lazy<StateProgressThreshold> =
    Lazy::new(|| StateProgressThreshold {
        max_non_epoch_no_progress_secs: 30.0,
        max_epoch_no_progress_secs: 30.0,
        max_non_epoch_round_gap: 10,
        max_epoch_round_gap: 10,
    });

/// Provides a forge config that runs the swarm forever (unless killed)
pub fn run_forever() -> ForgeConfig {
    ForgeConfig::default()
        .add_admin_test(GetMetadata)
        .with_genesis_module_bundle(aptos_cached_packages::head_release_bundle().clone())
        .add_aptos_test(RunForever)
}

pub fn local_test_suite() -> ForgeConfig {
    ForgeConfig::default()
        .add_aptos_test(FundAccount)
        .add_aptos_test(TransferCoins)
        .add_admin_test(GetMetadata)
        .add_network_test(RestartValidator)
        .add_network_test(EmitTransaction)
        .with_genesis_module_bundle(aptos_cached_packages::head_release_bundle().clone())
}

pub fn k8s_test_suite() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(30).unwrap())
        .add_aptos_test(FundAccount)
        .add_aptos_test(TransferCoins)
        .add_admin_test(GetMetadata)
        .add_network_test(EmitTransaction)
        .add_network_test(FrameworkUpgrade)
        .add_network_test(PerformanceBenchmark)
        // FrameworkUpgrade runs mixed binary versions, so keep HOTNESS_IN_EPILOGUE off (as the
        // compat and framework-upgrade suites do) to avoid old/new nodes disagreeing on output.
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            set_compatibility_test_features(helm_values);
        }))
}

fn mempool_config_practically_non_expiring(mempool_config: &mut MempoolConfig) {
    mempool_config.capacity = 3_000_000;
    mempool_config.capacity_bytes = (3_u64 * 1024 * 1024 * 1024) as usize;
    mempool_config.capacity_per_user = 100_000;
    mempool_config.system_transaction_timeout_secs = 5 * 60 * 60;
    mempool_config.system_transaction_gc_interval_ms = 5 * 60 * 60_000;
}

fn run_consensus_only_realistic_env_max_tps() -> ForgeConfig {
    let num_validators = 20;
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::MaxLoad {
                    mempool_backlog: 300000,
                })
                .txn_expiration_time_secs(5 * 60),
        )
        .add_network_test(CompositeNetworkTest::new(
            MultiRegionNetworkEmulationTest::mainnet_calibrated_for_validator_count(num_validators),
            CpuChaosTest::default(),
        ))
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            // no epoch change.
            helm_values["chain"]["epoch_duration_secs"] = (24 * 3600).into();
        }))
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            optimize_for_maximum_throughput(config, 20_000, 4_500, 3.0);
            state_sync_config_execute_transactions(&mut config.state_sync);
        }))
        // TODO(ibalajiarun): tune these success critiera after we have a better idea of the test behavior
        .with_success_criteria(
            SuccessCriteria::new(10000)
                .add_no_restarts()
                .add_wait_for_catchup_s(240)
                .add_chain_progress(PROGRESS_THRESHOLD_20_6.clone()),
        )
}

fn quorum_store_backlog_txn_limit_count(
    config: &mut NodeConfig,
    target_tps: usize,
    vn_latency: f64,
) {
    config
        .consensus
        .quorum_store
        .back_pressure
        .backlog_txn_limit_count = (target_tps as f64 * vn_latency) as u64;
    config
        .consensus
        .quorum_store
        .back_pressure
        .dynamic_max_txn_per_s = 4000;
}

pub fn optimize_for_maximum_throughput(
    config: &mut NodeConfig,
    target_tps: usize,
    max_txns_per_block: usize,
    vn_latency: f64,
) {
    mempool_config_practically_non_expiring(&mut config.mempool);

    config.consensus.max_sending_block_txns_after_filtering = max_txns_per_block as u64;
    config.consensus.max_sending_block_txns = config
        .consensus
        .max_sending_block_txns
        .max(max_txns_per_block as u64 * 3 / 2);
    config.consensus.max_receiving_block_txns =
        (config.consensus.max_sending_block_txns as f64 * 4.0 / 3.0) as u64;
    config.consensus.max_sending_block_bytes = 10 * 1024 * 1024;
    config.consensus.max_receiving_block_bytes = 12 * 1024 * 1024;
    config.consensus.pipeline_backpressure = vec![];
    config.consensus.chain_health_backoff = vec![];

    quorum_store_backlog_txn_limit_count(config, target_tps, vn_latency);

    config.consensus.quorum_store.sender_max_batch_txns = 500;
    config
        .consensus
        .min_max_txns_in_block_after_filtering_from_backpressure =
        2 * config.consensus.quorum_store.sender_max_batch_txns as u64;
    config.consensus.quorum_store.sender_max_batch_bytes = 4 * 1024 * 1024;
    config.consensus.quorum_store.sender_max_num_batches = 100;
    config.consensus.quorum_store.sender_max_total_txns = 4000;
    config.consensus.quorum_store.sender_max_total_bytes = 8 * 1024 * 1024;
    config.consensus.quorum_store.receiver_max_batch_txns = 1000;
    config.consensus.quorum_store.receiver_max_batch_bytes = 8 * 1024 * 1024;
    config.consensus.quorum_store.receiver_max_num_batches = 200;
    config.consensus.quorum_store.receiver_max_total_txns = 8000;
    config.consensus.quorum_store.receiver_max_total_bytes = 16 * 1024 * 1024;
}

fn twin_validator_test() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(7).unwrap())
        .with_initial_fullnode_count(5)
        .add_network_test(TwinValidatorTest)
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 300.into();
        }))
        .with_success_criteria(
            SuccessCriteria::new(5500)
                .add_no_restarts()
                .add_wait_for_catchup_s(60)
                .add_system_metrics_threshold(SYSTEM_12_CORES_5GB_THRESHOLD.clone())
                .add_chain_progress(RELIABLE_PROGRESS_THRESHOLD.clone()),
        )
}

fn different_node_speed_and_reliability_test() -> ForgeConfig {
    changing_working_quorum_test_helper(
        20,
        120,
        70,
        50,
        true,
        false,
        false,
        ChangingWorkingQuorumTest {
            min_tps: 30,
            always_healthy_nodes: 6,
            max_down_nodes: 5,
            num_large_validators: 3,
            add_execution_delay: true,
            check_period_s: 27,
        },
    )
}

fn large_test_only_few_nodes_down() -> ForgeConfig {
    changing_working_quorum_test_helper(
        60,
        120,
        100,
        70,
        false,
        false,
        false,
        ChangingWorkingQuorumTest {
            min_tps: 50,
            always_healthy_nodes: 40,
            max_down_nodes: 10,
            num_large_validators: 0,
            add_execution_delay: false,
            check_period_s: 27,
        },
    )
}

fn changing_working_quorum_test_high_load() -> ForgeConfig {
    changing_working_quorum_test_helper(
        16,
        120,
        500,
        300,
        false,
        true,
        true,
        ChangingWorkingQuorumTest {
            min_tps: 50,
            always_healthy_nodes: 0,
            max_down_nodes: 16,
            num_large_validators: 0,
            add_execution_delay: false,
            // Use longer check duration, as we are bringing enough nodes
            // to require state-sync to catch up to have consensus.
            check_period_s: 53,
        },
    )
}

fn pq_slim_buffer_test(rounds: u64, paced: bool) -> ForgeConfig {
    let mut suite = changing_working_quorum_test_helper(
        40,
        300,
        100,
        70,
        true,
        true,
        true,
        ChangingWorkingQuorumTest {
            min_tps: 15,
            always_healthy_nodes: 2,
            max_down_nodes: 13,
            num_large_validators: 0,
            add_execution_delay: false,
            check_period_s: 53,
        },
    );
    let genesis = suite.genesis_helm_config_fn.take();
    let validator_config = suite.validator_override_node_config_fn.take();
    suite
        .with_initial_fullnode_count(0)
        .with_genesis_helm_config_fn(Arc::new(move |values| {
            if let Some(configure) = &genesis {
                configure(values);
            }
            max_load_50_validators_genesis(values);
        }))
        .with_validator_override_node_config_fn(Arc::new(move |config, base_config| {
            if let Some(configure) = &validator_config {
                configure(config, base_config);
            }
            config.consensus.slim_vote_msgs = true;
            config.consensus.slim_proposal_msgs = false;
            config.consensus.slim_opt_proposal_msgs = false;
            config.consensus.slim_round_timeout_msgs = true;
            config.consensus.slim_future_vote_rounds = Some(rounds);
            if paced {
                // A larger block budget keeps the 100 TPS load sustainable at 3 blocks/s.
                config.consensus.max_sending_block_txns = 100;
                config.consensus.max_receiving_block_txns = 100;
                let failpoints = config.failpoints.get_or_insert_with(Default::default);
                for name in [
                    "consensus::send::broadcast_proposal",
                    "consensus::send::broadcast_opt_proposal",
                ] {
                    failpoints.insert(name.to_owned(), "sleep(370)".to_owned());
                }
            }
        }))
        .add_network_test(super::super::ReportConsensusMessageBytes { slim: true })
        .add_network_test(ReportSlimBufferMetrics { rounds })
}

fn pq_slim_cadence_test(paced: bool) -> ForgeConfig {
    pq_slim_buffer_test(2, paced).add_network_test(ReportConsensusEgressAndCadence { paced })
}

fn pq_slim_max_load_test(paced: bool, max_block_txns_after_filtering: Option<u64>) -> ForgeConfig {
    let mut suite = pq_slim_cadence_test(paced);
    let validator_config = suite.validator_override_node_config_fn.take();
    let max_load = suite.get_emit_job().clone().mode(EmitJobMode::MaxLoad {
        mempool_backlog: 40_000,
    });
    suite
        .with_emit_job(max_load)
        .with_validator_override_node_config_fn(Arc::new(move |config, base_config| {
            if let Some(configure) = &validator_config {
                configure(config, base_config);
            }
            // Use the standard payload limits for the throughput comparison.
            let consensus = &mut config.consensus;
            let base = &base_config.consensus;
            consensus.max_sending_block_txns = base.max_sending_block_txns;
            consensus.max_receiving_block_txns = base.max_receiving_block_txns;
            consensus.quorum_store.sender_max_batch_txns = base.quorum_store.sender_max_batch_txns;
            consensus.quorum_store.receiver_max_batch_txns =
                base.quorum_store.receiver_max_batch_txns;
            if let Some(max_txns) = max_block_txns_after_filtering {
                // Allow room for duplicate transactions across batches before filtering.
                consensus.max_sending_block_txns = 2 * max_txns;
                consensus.max_receiving_block_txns = 2 * consensus.max_sending_block_txns;
                consensus.max_sending_block_txns_after_filtering = max_txns;
                consensus.max_sending_opt_block_txns_after_filtering = max_txns;
                consensus.max_sending_inline_txns = max_txns;
                for backpressure in &mut consensus.pipeline_backpressure {
                    backpressure.max_sending_block_txns_after_filtering_override = max_txns;
                }
                if let Some(txn_limit) = consensus
                    .execution_backpressure
                    .as_mut()
                    .and_then(|backpressure| backpressure.txn_limit.as_mut())
                {
                    txn_limit.min_calibrated_txns_per_block = max_txns;
                }
            }
        }))
        .add_network_test(ReportConsensusRoundAdvances)
}

fn pq_slim_delayed_proof_test(paced: bool) -> ForgeConfig {
    let mut suite = pq_slim_max_load_test(paced, Some(6_000));
    let validator_config = suite.validator_override_node_config_fn.take();
    suite
        .with_validator_override_node_config_fn(Arc::new(move |config, base_config| {
            if let Some(configure) = &validator_config {
                configure(config, base_config);
            }
            config.consensus.quorum_store.proof_broadcast_delay_ms = 500;
        }))
        .add_network_test(ReportDelayedProofs)
        .add_network_test(ReportBlockTransactions)
}

fn pq_slim_no_execution_limits_test(paced: bool) -> ForgeConfig {
    let mut suite = pq_slim_delayed_proof_test(paced);
    let configure_genesis = suite.genesis_helm_config_fn.take().unwrap();
    suite
        .without_execution_backpressure()
        .with_genesis_helm_config_fn(Arc::new(move |values| {
            configure_genesis(values);
            let execution_config = &mut values["chain"]["on_chain_execution_config"];
            let config = serde_yaml::from_value(execution_config.clone())
                .expect("valid genesis execution config");
            let OnChainExecutionConfig::V7(mut config) = config else {
                panic!("Expected V7 genesis execution config");
            };
            config.block_gas_limit_type = BlockGasLimitType::NoLimit;
            config.enable_per_block_gas_limit = false;
            *execution_config = serde_yaml::to_value(OnChainExecutionConfig::V7(config))
                .expect("serialize genesis execution config");
        }))
}

fn pq_slim_qs_vote_test(paced: bool, batch_vote_delay_ms: u64) -> ForgeConfig {
    let mut suite = pq_slim_no_execution_limits_test(paced);
    let configure_validator = suite.validator_override_node_config_fn.take().unwrap();
    suite
        .with_validator_override_node_config_fn(Arc::new(move |config, base_config| {
            configure_validator(config, base_config);
            config.consensus.quorum_store.proof_broadcast_delay_ms = 0;
            config.consensus.quorum_store.batch_vote_delay_ms = batch_vote_delay_ms;
        }))
        .add_network_test(ReportConsensusTimeoutReasons)
}

// The emitter targets two validators. Leave retention, memory, load and
// consensus unchanged while testing for a per-author disk bottleneck.
const CEILING_DB_QUOTA: usize = 2_000_000_000;

#[derive(Clone, Copy)]
enum TransferProfile {
    Default,
    LargerOutputs,
    LargerOutputsTwoPeers,
}

fn simple_it_capacity(
    interval: Option<u64>,
    down: usize,
    transfer: TransferProfile,
) -> ForgeConfig {
    let mut suite = simple_it_suite(interval, down, true);
    let validator = suite.validator_override_node_config_fn.take().unwrap();
    suite.with_validator_override_node_config_fn(Arc::new(move |config, base| {
        validator(config, base);
        config.consensus.quorum_store.db_quota = CEILING_DB_QUOTA;
        // Only transaction outputs are requested by these suites. Keep the
        // byte limits, proof checks and prefetch window unchanged.
        if !matches!(transfer, TransferProfile::Default) {
            config
                .state_sync
                .aptos_data_client
                .max_transaction_output_chunk_size = 4000;
            config
                .state_sync
                .storage_service
                .max_transaction_output_chunk_size = 4000;
        }
        if matches!(transfer, TransferProfile::LargerOutputsTwoPeers) {
            config
                .state_sync
                .aptos_data_client
                .data_multi_fetch_config
                .max_peers_for_multi_fetch = 2;
        }
    }))
}

fn simple_it_suite(interval: Option<u64>, down: usize, optimistic: bool) -> ForgeConfig {
    let mut suite = pq_slim_qs_vote_test(false, 0);
    let genesis = suite.genesis_helm_config_fn.take().unwrap();
    let validator = suite.validator_override_node_config_fn.take().unwrap();
    suite
        .with_genesis_helm_config_fn(Arc::new(move |values| {
            genesis(values);
            // Isolate ordering and within-epoch recovery from validator set changes.
            values["chain"]["epoch_duration_secs"] = 3600.into();
        }))
        .with_validator_override_node_config_fn(Arc::new(move |config, base| {
            validator(config, base);
            config.consensus.simple_it_checkpoint_blocks = interval;
            // Without pull parameters ProofManager downgrades to V1 and
            // filters out all V2 batches. Both engines need the same provider.
            config.consensus.simple_it_proven_batches = true;
            // Repair needs the original bytes even after proofs expire.
            config.consensus.quorum_store.batch_expiration_buffer_secs = 600;
            config.consensus.enable_optimistic_proposal_tx = optimistic;
            config.consensus.slim_vote_msgs = false;
            config.consensus.slim_round_timeout_msgs = false;
            config.consensus.quorum_store.enable_opt_quorum_store = false;
        }))
        .with_network_tests(vec![
            Box::new(ChangingWorkingQuorumTest {
                min_tps: 15,
                always_healthy_nodes: 2,
                max_down_nodes: down,
                num_large_validators: 0,
                add_execution_delay: false,
                check_period_s: 53,
            }),
            Box::new(ReportConsensusEgressAndCadence { paced: false }),
            Box::new(super::super::ReportConsensusMessageBytes { slim: false }),
            Box::new(ReportBlockTransactions),
            Box::new(ReportRecovery {
                simple_it: interval.is_some(),
                optimistic,
            }),
        ])
}

struct ReportRecovery {
    simple_it: bool,
    optimistic: bool,
}
impl Test for ReportRecovery {
    fn name(&self) -> &'static str {
        if self.simple_it {
            "network::simple-it-checkpoints"
        } else {
            "network::bls-storage-egress"
        }
    }
}
#[async_trait]
impl NetworkTest for ReportRecovery {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        // State sync moves traffic out of the consensus protocols. Report
        // all storage RPC requests and replies separately, including baseline
        // polling that would occur even without a large repair.
        let storage_query = r#"sum(aptos_network_app_outbound_traffic_sum{role="validator",metric="size",protocol_id="StorageServiceRpc"})"#;
        let storage = swarm
            .read()
            .await
            .query_metrics(storage_query, None, None)
            .await?;
        let total = storage
            .as_instant()
            .and_then(|v| v.first())
            .map(|s| s.sample().value())
            .ok_or_else(|| anyhow::anyhow!("missing validator storage RPC bytes"))?;
        anyhow::ensure!(
            total.is_finite() && total > 0.0,
            "invalid storage RPC bytes"
        );
        ctx.report_text(format!(
            "Encoded validator storage RPC outbound bytes total={total:.0}"
        ))
        .await;
        // Quota counters are initialized lazily. Include the creation
        // counter so an empty query is distinguishable from no rejections.
        let query = r#"sum by (__name__) ({__name__=~"quorum_store_(created_batch_count|exceeded_storage_quota_count|exceeded_batch_quota_count)",role="validator"})"#;
        let report = match swarm.read().await.query_metrics(query, None, None).await {
            Ok(samples) => {
                let totals: std::collections::BTreeMap<_, _> = samples
                    .as_instant()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|s| Some((s.metric().get("__name__")?.clone(), s.sample().value())))
                    .collect();
                format!("Quorum Store batch creation and quota counters {totals:?}")
            },
            Err(e) => format!("Quorum Store quota metrics unavailable ({e})"),
        };
        ctx.report_text(report).await;
        // Capture all validators, including a returning node that did not
        // finish its last transfer. RPCs and pipeline stages overlap.
        for (name, query) in [
            (
                "pipeline",
                r#"sum by (__name__, label) ({__name__=~"aptos_state_sync_storage_synchronizer_(latencies|chunk_sizes)_(sum|count)",role="validator"})"#,
            ),
            (
                "requests",
                r#"sum by (__name__, request_type) ({__name__=~"aptos_data_client_request_latencies_(sum|count)",role="validator"})"#,
            ),
            (
                "per validator",
                r#"sum by (__name__, pod, kubernetes_pod_name, pod_name, instance, peer_id, label) ({__name__=~"aptos_state_sync_storage_synchronizer_(latencies|chunk_sizes)_sum",role="validator",label=~"apply_chunk|commit_chunk|update_ledger|applied_transaction_outputs"})"#,
            ),
        ] {
            let report = match swarm.read().await.query_metrics(query, None, None).await {
                Ok(samples) => {
                    let mut totals = std::collections::BTreeMap::new();
                    let mut missing_identity = false;
                    for sample in samples.as_instant().unwrap_or_default() {
                        let labels = sample.metric();
                        let mut parts = vec![];
                        if name == "per validator" {
                            let Some(id) = [
                                "pod",
                                "kubernetes_pod_name",
                                "pod_name",
                                "instance",
                                "peer_id",
                            ]
                            .iter()
                            .find_map(|field| labels.get(*field).filter(|v| !v.is_empty())) else {
                                missing_identity = true;
                                break;
                            };
                            parts.push(id.as_str());
                        }
                        parts.extend(
                            ["__name__", "label", "request_type"]
                                .iter()
                                .filter_map(|field| labels.get(*field).map(String::as_str)),
                        );
                        *totals.entry(parts.join("/")).or_insert(0.0) += sample.sample().value();
                    }
                    if missing_identity || totals.is_empty() {
                        format!(
                            "Validator state sync {name} unavailable (missing samples or identity)"
                        )
                    } else {
                        format!("Validator state sync {name} {totals:?}")
                    }
                },
                Err(e) => format!("Validator state sync {name} unavailable ({e})"),
            };
            ctx.report_text(report).await;
        }
        if !self.simple_it {
            let query = r#"sum by (type) (aptos_consensus_sent_msg_bytes{role="validator",type=~"VoteMsg|OptProposalMsg|SimpleIT.*"})"#;
            let metrics = swarm.read().await.query_metrics(query, None, None).await?;
            let mut voted = false;
            let mut optimistic = false;
            for sample in metrics.as_instant().unwrap_or_default() {
                if sample.sample().value() > 0.0 {
                    match sample.metric().get("type").map(String::as_str) {
                        Some("VoteMsg") => voted = true,
                        Some("OptProposalMsg") => optimistic = true,
                        _ => anyhow::bail!("unexpected Simple-IT traffic in BLS control"),
                    }
                }
            }
            anyhow::ensure!(voted, "missing ordinary BLS votes");
            anyhow::ensure!(
                optimistic == self.optimistic,
                "unexpected BLS optimistic proposal activity"
            );
            return Ok(());
        }
        let query = r#"sum by (event) (aptos_consensus_pq_checkpoint_events{role="validator"})"#;
        let metrics = swarm.read().await.query_metrics(query, None, None).await?;
        let events: std::collections::BTreeMap<_, _> = metrics
            .as_instant()
            .unwrap_or_default()
            .iter()
            .filter_map(|s| Some((s.metric().get("event")?.clone(), s.sample().value())))
            .collect();
        let report =
            format!("Simple-IT ordering, repair and SLH-DSA checkpoint events: {events:?}");
        println!("{report}");
        ctx.report_text(report).await;
        for name in ["ordered", "scheduled", "signed", "certified"] {
            anyhow::ensure!(
                events.get(name).is_some_and(|value| *value > 0.0),
                "missing {name} events"
            );
        }
        let value = |key: &str| events.get(key).copied().unwrap_or_default();
        ctx.report_text(format!(
            "Simple-IT direct installs {:.0}, buffered {:.0}, drained {:.0}, dropped {:.0}, replay batches sent {:.0}",
            value("direct_installed"),value("sync_buffered"),value("sync_buffer_drained"),value("sync_buffer_full"),value("replay_batch_sent")
        )).await;
        anyhow::ensure!(
            value("state_sync_skipped_checkpoint") == 0.0
                && value("state_sync_checkpoint_expected")
                    == value("state_sync_checkpoint_existing")
                        + value("state_sync_checkpoint_restored")
                && (value("state_synced") == 0.0
                    || value("checkpoint_verified_repair") >= value("state_synced")),
            "incomplete Simple-IT checkpoint coverage"
        );
        for suffix in ["sum", "count"] {
            let query = format!(
                r#"sum by (phase) (aptos_consensus_simple_it_repair_seconds_{suffix}{{role="validator"}})"#
            );
            let data = swarm.read().await.query_metrics(&query, None, None).await?;
            let samples: std::collections::BTreeMap<_, _> = data
                .as_instant()
                .unwrap_or_default()
                .iter()
                .filter_map(|s| Some((s.metric().get("phase")?.clone(), s.sample().value())))
                .collect();
            ctx.report_text(format!(
                "Simple-IT repair phase seconds {suffix}={samples:?}"
            ))
            .await;
        }
        let optimistic = events
            .get("optimistic_proposal")
            .is_some_and(|value| *value > 0.0);
        anyhow::ensure!(
            optimistic == self.optimistic,
            "unexpected Simple-IT optimistic proposal activity"
        );
        // A larger recovery buffer must not mask sustained signing lag.
        // Check each validator against the previous queue capacity even
        // when a validator has yet to finish its first signature.
        let lag_query = r#"max(
            (sum without (event) (aptos_consensus_pq_checkpoint_events{role="validator",event="scheduled"})
            - sum without (event) (aptos_consensus_pq_checkpoint_events{role="validator",event="signed"}))
            or sum without (event) (aptos_consensus_pq_checkpoint_events{role="validator",event="scheduled"})
        )"#;
        let lag = swarm
            .read()
            .await
            .query_metrics(lag_query, None, None)
            .await?;
        let outstanding = lag
            .as_instant()
            .and_then(|v| v.first())
            .map(|s| s.sample().value())
            .ok_or_else(|| anyhow::anyhow!("missing checkpoint signing backlog"))?;
        ctx.report_text(format!(
            "Maximum pending Simple-IT signatures per pod: {outstanding}"
        ))
        .await;
        anyhow::ensure!(
            outstanding <= 32.0,
            "checkpoint signer behind by {outstanding} jobs"
        );
        for name in [
            "vote_invalid",
            "binding_failed",
            "sign_failed",
            "checkpoint_queue_full",
            "sign_queue_full",
        ] {
            anyhow::ensure!(
                events.get(name).is_none_or(|value| *value == 0.0),
                "checkpoint error {name}"
            );
        }
        Ok(())
    }
}

struct ReportConsensusTimeoutReasons;

impl Test for ReportConsensusTimeoutReasons {
    fn name(&self) -> &'static str {
        "network::consensus-timeout-reasons"
    }
}

#[async_trait]
impl NetworkTest for ReportConsensusTimeoutReasons {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        let query =
            r#"sum by (reason) (aptos_consensus_agg_round_timeout_reason{role="validator"})"#;
        let metrics = swarm.read().await.query_metrics(query, None, None).await?;
        let counters: std::collections::BTreeMap<_, _> = metrics
            .as_instant()
            .unwrap_or_default()
            .iter()
            .filter_map(|sample| {
                let reason = sample.metric().get("reason")?;
                Some((reason.as_str(), sample.sample().value()))
            })
            .collect();
        let report =
            format!("Validator timeout certificate reasons since swarm launch: {counters:?}");
        println!("{report}");
        ctx.report_text(report).await;
        Ok(())
    }
}

struct ReportBlockTransactions;

impl Test for ReportBlockTransactions {
    fn name(&self) -> &'static str {
        "network::block-transaction-counts"
    }
}

#[async_trait]
impl NetworkTest for ReportBlockTransactions {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        let query = r#"sum by (stat, type, reason, pull_kind) (label_replace({__name__=~"(txns_in_block|aptos_consensus_txns_cut_by_block_preparer|aptos_execution_block_txns_cut_by_limit|aptos_proposer_max_block_txns_to_execute|quorum_store_consensus_pull_num_unique_txns)_(sum|count)",role="validator"},"stat","$1","__name__","(.*)"))"#;
        let report = match swarm.read().await.query_metrics(query, None, None).await {
            Ok(metrics) => {
                let mut samples: Vec<_> = metrics
                    .as_instant()
                    .unwrap_or_default()
                    .iter()
                    .map(|sample| {
                        let labels: std::collections::BTreeMap<_, _> =
                            sample.metric().iter().collect();
                        (labels, sample.sample().value())
                    })
                    .collect();
                samples.sort_by(|(left, _), (right, _)| left.cmp(right));
                format!("Block transaction metrics since swarm launch (validator observations): {samples:?}")
            },
            Err(error) => format!("Block transaction metrics unavailable: {error}"),
        };
        println!("{report}");
        ctx.report_text(report).await;
        Ok(())
    }
}

struct ReportDelayedProofs;

impl Test for ReportDelayedProofs {
    fn name(&self) -> &'static str {
        "network::quorum-store-delayed-proofs"
    }
}

#[async_trait]
impl NetworkTest for ReportDelayedProofs {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        let query = r#"sum by (__name__, outcome) ({__name__=~"quorum_store_delayed_(proof|batch_vote)_count",role="validator"})"#;
        let report = match swarm.read().await.query_metrics(query, None, None).await {
            Ok(metrics) => {
                let counters: std::collections::BTreeMap<_, _> = metrics
                    .as_instant()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|sample| {
                        let metric = sample.metric().get("__name__")?;
                        let outcome = sample.metric().get("outcome")?;
                        Some(((metric.as_str(), outcome.as_str()), sample.sample().value()))
                    })
                    .collect();
                format!(
                    "Delayed Quorum Store vote and proof outcomes since swarm launch: {counters:?}"
                )
            },
            Err(error) => format!("Delayed Quorum Store proof metrics unavailable: {error}"),
        };
        println!("{report}");
        ctx.report_text(report).await;
        Ok(())
    }
}

struct ReportConsensusRoundAdvances;

impl Test for ReportConsensusRoundAdvances {
    fn name(&self) -> &'static str {
        "network::consensus-round-advances"
    }
}

#[async_trait]
impl NetworkTest for ReportConsensusRoundAdvances {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        let query = r#"sum by (counter) (label_replace({__name__=~"aptos_consensus_(qc_rounds_count|timeout_rounds_count|timeout_count)",role="validator"},"counter","$1","__name__","aptos_consensus_(.*)"))"#;
        let metrics = swarm.read().await.query_metrics(query, None, None).await?;
        let counters: std::collections::BTreeMap<_, _> = metrics
            .as_instant()
            .unwrap_or_default()
            .iter()
            .filter_map(|sample| {
                let name = sample.metric().get("counter")?;
                Some((name.as_str(), sample.sample().value()))
            })
            .collect();
        let report = format!("Validator consensus counters since swarm launch: {counters:?}");
        println!("{report}");
        ctx.report_text(report).await;
        anyhow::ensure!(counters.len() == 3, "Incomplete consensus counters");
        Ok(())
    }
}

struct ReportConsensusEgressAndCadence {
    paced: bool,
}

impl Test for ReportConsensusEgressAndCadence {
    fn name(&self) -> &'static str {
        "network::consensus-egress-and-cadence"
    }
}

#[async_trait]
impl NetworkTest for ReportConsensusEgressAndCadence {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        let query = r#"sum by (protocol_id) (aptos_network_app_outbound_traffic_sum{role="validator",metric="size",protocol_id=~"Consensus(DirectSend|Rpc).*"})"#;
        let metrics = swarm.read().await.query_metrics(query, None, None).await?;
        let by_protocol: std::collections::BTreeMap<_, _> = metrics
            .as_instant()
            .unwrap_or_default()
            .iter()
            .filter_map(|sample| {
                Some((
                    sample.metric().get("protocol_id")?.clone(),
                    sample.sample().value(),
                ))
            })
            .collect();
        let total: f64 = by_protocol.values().sum();
        anyhow::ensure!(total > 0.0, "No encoded consensus egress samples");
        ctx.report_text(format!(
            "Encoded consensus outbound bytes total={total:.0} by_protocol={by_protocol:?}"
        ))
        .await;

        // Read one consistent prefix of the committed block stream even as the chain advances.
        let (_, client) = swarm
            .read()
            .await
            .get_client_with_newest_ledger_version()
            .await
            .ok_or_else(|| anyhow::anyhow!("No validator ledger available for cadence check"))?;
        let (latest, state) = client
            .get_new_block_events_bcs(None, Some(1))
            .await?
            .into_parts();
        let last = latest
            .first()
            .ok_or_else(|| anyhow::anyhow!("No committed block events"))?
            .sequence_number;
        let mut next = state.oldest_block_height.max(1); // Skip the genesis event.
        let mut timestamps = Vec::new();
        let mut previous_version = None;
        let mut block_version_deltas = Vec::new();
        while next <= last {
            let limit = (last - next + 1).min(1000) as u16;
            let events = client
                .get_new_block_events_bcs(Some(next), Some(limit))
                .await?
                .into_inner();
            anyhow::ensure!(!events.is_empty(), "Missing block event at sequence {next}");
            for block in events {
                anyhow::ensure!(
                    block.sequence_number == next,
                    "Missing block event at sequence {next}"
                );
                timestamps.push(block.event.proposed_time());
                if let Some(previous) = previous_version {
                    block_version_deltas.push(block.version - previous);
                }
                previous_version = Some(block.version);
                next += 1;
            }
        }
        anyhow::ensure!(
            timestamps.len() >= 4,
            "Too few blocks to validate block cadence"
        );
        anyhow::ensure!(
            timestamps.is_sorted(),
            "Committed block timestamps went backwards"
        );
        let mut window_start = 0;
        let mut peak_blocks = 0;
        for (index, timestamp) in timestamps.iter().enumerate() {
            while timestamp - timestamps[window_start] >= 1_000_000 {
                window_start += 1;
            }
            peak_blocks = peak_blocks.max(index + 1 - window_start);
        }
        let elapsed_usecs = timestamps[timestamps.len() - 1] - timestamps[0];
        anyhow::ensure!(
            elapsed_usecs > 0,
            "Block timestamps have no measurable elapsed time"
        );
        let average = (timestamps.len() - 1) as f64 * 1_000_000.0 / elapsed_usecs as f64;
        ctx.report_text(format!(
            "Committed block cadence blocks={} elapsed_secs={:.3} avg_blocks_per_sec={average:.3} peak_rolling_blocks_per_sec={peak_blocks}",
            timestamps.len(),
            elapsed_usecs as f64 / 1_000_000.0,
        ))
        .await;
        let mean_block_version_delta =
            block_version_deltas.iter().sum::<u64>() as f64 / block_version_deltas.len() as f64;
        let max_block_version_delta = block_version_deltas.iter().copied().max().unwrap_or(0);
        let blocks_above_5000 = block_version_deltas
            .iter()
            .filter(|&&size| size > 5_000)
            .count();
        ctx.report_text(format!(
            "Committed block ledger transactions blocks={} avg={mean_block_version_delta:.2} max={max_block_version_delta} above_5000={blocks_above_5000}",
            block_version_deltas.len(),
        ))
        .await;
        anyhow::ensure!(
            !self.paced || peak_blocks <= 3,
            "Paced run exceeded 3 blocks in a rolling second: {peak_blocks}"
        );
        Ok(())
    }
}

struct ReportSlimBufferMetrics {
    rounds: u64,
}

impl Test for ReportSlimBufferMetrics {
    fn name(&self) -> &'static str {
        "network::slim-buffer-metrics"
    }
}

#[async_trait]
impl NetworkTest for ReportSlimBufferMetrics {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        let query = r#"sum by (type, outcome) (aptos_consensus_slim_vote_msgs{role="validator"})"#;
        let result = swarm.read().await.query_metrics(query, None, None).await;
        let report = match result {
            Ok(result) => {
                let counts: std::collections::BTreeMap<_, _> = result
                    .as_instant()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|sample| {
                        let labels = sample.metric();
                        let kind = labels.get("type")?;
                        let outcome = labels.get("outcome")?;
                        Some((format!("{kind}:{outcome}"), sample.sample().value()))
                    })
                    .collect();
                format!(
                    "Slim buffer window={} rounds outcomes={counts:?}",
                    self.rounds
                )
            },
            Err(error) => format!(
                "Slim buffer metrics unavailable ({} rounds): {error}",
                self.rounds
            ),
        };
        println!("{report}");
        ctx.report_text(report).await;
        Ok(())
    }
}

fn changing_working_quorum_test() -> ForgeConfig {
    changing_working_quorum_test_helper(
        16,
        120,
        100,
        70,
        true,
        true,
        true,
        ChangingWorkingQuorumTest {
            min_tps: 15,
            always_healthy_nodes: 0,
            max_down_nodes: 16,
            num_large_validators: 0,
            add_execution_delay: false,
            // Use longer check duration, as we are bringing enough nodes
            // to require state-sync to catch up to have consensus.
            check_period_s: 53,
        },
    )
}

fn consensus_stress_test() -> ForgeConfig {
    changing_working_quorum_test_helper(
        10,
        60,
        100,
        80,
        true,
        false,
        false,
        ChangingWorkingQuorumTest {
            min_tps: 50,
            always_healthy_nodes: 10,
            max_down_nodes: 0,
            num_large_validators: 0,
            add_execution_delay: false,
            check_period_s: 27,
        },
    )
}

fn background_emit_request(high_gas_price: bool) -> EmitJobRequest {
    let mut result = EmitJobRequest::default()
        .num_accounts_mode(NumAccountsMode::TransactionsPerAccount(1))
        .mode(EmitJobMode::ConstTps { tps: 10 });
    if high_gas_price {
        result = result.gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE);
    }
    result
}

pub fn background_traffic_for_sweep(num_cases: usize) -> Option<BackgroundTraffic> {
    Some(BackgroundTraffic {
        traffic: background_emit_request(true),
        criteria: std::iter::repeat_n(9.5, num_cases)
            .map(|min_tps| {
                SuccessCriteria::new_float(min_tps)
                    .add_max_expired_tps(0.1)
                    .add_max_failed_submission_tps(0.0)
            })
            .collect(),
    })
}

pub fn background_traffic_for_sweep_with_latency(
    criteria_expired_p50_and_p90: &[(f64, f32, f32)],
    high_gas_price: bool,
) -> Option<BackgroundTraffic> {
    Some(BackgroundTraffic {
        traffic: background_emit_request(high_gas_price),
        criteria: criteria_expired_p50_and_p90
            .iter()
            .map(|(expired, p50, p90)| {
                SuccessCriteria::new_float(9.5)
                    .add_max_expired_tps(*expired)
                    .add_max_failed_submission_tps(0.0)
                    .add_latency_threshold(*p50, LatencyType::P50)
                    .add_latency_threshold(*p90, LatencyType::P90)
            })
            .collect(),
    })
}

fn load_vs_perf_benchmark() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(20).unwrap())
        .with_initial_fullnode_count(10)
        .add_network_test(LoadVsPerfBenchmark {
            test: Box::new(PerformanceBenchmark),
            workloads: Workloads::TPS(vec![
                200, 1000, 3000, 5000, 7000, 7500, 8000, 9000, 10000, 12000, 15000,
            ]),
            criteria: Vec::new(),
            background_traffic: None,
        })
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

pub(crate) fn single_cluster_test(
    duration: Duration,
    num_validators: usize,
    num_fullnodes: usize,
) -> ForgeConfig {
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
            // Memory starts around 8GB, and grows around 1.4GB/hr in this test.
            // Check that we don't use more than final expected memory for more than 20% of the time.
            MetricsThreshold::new_gb(8.0 + 1.4 * (duration_secs as f64 / 3600.0), 20),
        ))
        .add_no_restarts()
        .add_wait_for_catchup_s(
            // Give at least 60s for catchup, give 10% of the run for longer durations.
            (duration.as_secs() / 10).max(60),
        )
        .add_chain_progress(StateProgressThreshold {
            max_non_epoch_no_progress_secs: 15.0,
            max_epoch_no_progress_secs: 16.0,
            max_non_epoch_round_gap: 4,
            max_epoch_round_gap: 4,
        });

    // If the test is short lived, we should verify that there are no fullnode failures
    if !long_running {
        success_criteria = success_criteria.add_no_fullnode_failures();
    }

    // Create the test
    let mempool_backlog = 300;
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(num_fullnodes)
        .add_network_test(TwoTrafficsTest {
            inner_traffic: EmitJobRequest::default()
                .mode(EmitJobMode::MaxLoad { mempool_backlog })
                .init_gas_price_multiplier(20),
            inner_success_criteria: SuccessCriteria::new(10),
        })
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
        .with_fullnode_override_node_config_fn(Arc::new(|config, _| {
            // Increase the consensus observer fallback thresholds
            config
                .consensus_observer
                .observer_fallback_progress_threshold_ms = 30_000; // 30 seconds
            config
                .consensus_observer
                .observer_fallback_sync_lag_threshold_ms = 45_000; // 45 seconds
        }))
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: 10 })
                .gas_price(5 * aptos_global_constants::GAS_UNIT_PRICE),
        )
        .with_success_criteria(success_criteria)
        .with_validator_resource_override(resource_override)
        .with_fullnode_resource_override(resource_override)
}

pub fn mixed_emit_job() -> EmitJobRequest {
    EmitJobRequest::default()
        .mode(EmitJobMode::MaxLoad {
            mempool_backlog: 10000,
        })
        .transaction_mix(vec![
            // To test both variants, make module publish with such frequency, so that there are
            // similar number of sequential and parallel blocks.
            // For other transactions, make more expensive transactions somewhat rarer.
            (
                TransactionTypeArg::AccountGeneration.materialize_default(),
                10000,
            ),
            (
                TransactionTypeArg::CoinTransfer.materialize_default(),
                10000,
            ),
            (TransactionTypeArg::PublishPackage.materialize_default(), 3),
            (
                TransactionTypeArg::Batch100Transfer.materialize_default(),
                100,
            ),
            (
                TransactionTypeArg::VectorPicture30k.materialize_default(),
                100,
            ),
            (
                TransactionTypeArg::SmartTablePicture30KWith200Change.materialize(
                    1,
                    true,
                    WorkflowProgress::when_done_default(),
                ),
                100,
            ),
            (
                TransactionTypeArg::TokenV2AmbassadorMint.materialize_default(),
                10000,
            ),
            (
                TransactionTypeArg::ModifyGlobalResource.materialize_default(),
                1000,
            ),
            (
                TransactionTypeArg::ModifyGlobalResourceAggV2.materialize_default(),
                1000,
            ),
            (
                TransactionTypeArg::ModifyGlobalFlagAggV2.materialize_default(),
                1000,
            ),
            (
                TransactionTypeArg::ModifyGlobalBoundedAggV2.materialize_default(),
                1000,
            ),
            (
                TransactionTypeArg::ResourceGroupsGlobalWriteTag1KB.materialize_default(),
                1000,
            ),
            (
                TransactionTypeArg::ResourceGroupsGlobalWriteAndReadTag1KB.materialize_default(),
                1000,
            ),
            (
                TransactionTypeArg::TokenV1NFTMintAndTransferSequential.materialize_default(),
                1000,
            ),
            (
                TransactionTypeArg::TokenV1FTMintAndTransfer.materialize_default(),
                10000,
            ),
        ])
}

// framework_usecases can have new features, so might fail publishing.
pub fn mixed_compatible_emit_job() -> EmitJobRequest {
    // The pre-upgrade chain's maximum_number_of_gas_units is 2_000_000 (the old MAX_GAS_AMOUNT
    // before the 10x gas cost increase). Submitting transactions with a higher max_gas would
    // fail with MAX_GAS_UNITS_EXCEEDS_MAX_GAS_UNITS_BOUND on nodes that haven't been upgraded yet.
    EmitJobRequest::default()
        .max_gas_per_txn(2_000_000)
        .mode(EmitJobMode::MaxLoad {
            mempool_backlog: 10000,
        })
        .transaction_mix(vec![
            // To test both variants, make module publish with such frequency, so that there are
            // similar number of sequential and parallel blocks.
            // For other transactions, make more expensive transactions somewhat rarer.
            (
                TransactionTypeArg::AccountGeneration.materialize_default(),
                10000,
            ),
            (
                TransactionTypeArg::CoinTransfer.materialize_default(),
                10000,
            ),
            (TransactionTypeArg::PublishPackage.materialize_default(), 3),
            (
                TransactionTypeArg::Batch100Transfer.materialize_default(),
                100,
            ),
            (
                TransactionTypeArg::VectorPicture30k.materialize_default(),
                100,
            ),
            (
                TransactionTypeArg::SmartTablePicture30KWith200Change.materialize(
                    1,
                    true,
                    WorkflowProgress::when_done_default(),
                ),
                100,
            ),
            (
                TransactionTypeArg::TokenV2AmbassadorMint.materialize_default(),
                10000,
            ),
            // (
            //     TransactionTypeArg::ModifyGlobalResource.materialize_default(),
            //     1000,
            // ),
            // (
            //     TransactionTypeArg::ModifyGlobalResourceAggV2.materialize_default(),
            //     1000,
            // ),
            // (
            //     TransactionTypeArg::ModifyGlobalFlagAggV2.materialize_default(),
            //     1000,
            // ),
            // (
            //     TransactionTypeArg::ModifyGlobalBoundedAggV2.materialize_default(),
            //     1000,
            // ),
            // (
            //     TransactionTypeArg::ResourceGroupsGlobalWriteTag1KB.materialize_default(),
            //     1000,
            // ),
            // (
            //     TransactionTypeArg::ResourceGroupsGlobalWriteAndReadTag1KB.materialize_default(),
            //     1000,
            // ),
            // (
            //     TransactionTypeArg::TokenV1NFTMintAndTransferSequential.materialize_default(),
            //     1000,
            // ),
            // (
            //     TransactionTypeArg::TokenV1FTMintAndTransfer.materialize_default(),
            //     10000,
            // ),
        ])
}

fn fullnode_reboot_stress_test() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(7).unwrap())
        .with_initial_fullnode_count(7)
        .add_network_test(FullNodeRebootStressTest)
        .with_emit_job(EmitJobRequest::default().mode(EmitJobMode::ConstTps { tps: 5000 }))
        .with_success_criteria(SuccessCriteria::new(2000).add_wait_for_catchup_s(600))
}

fn validator_reboot_stress_test() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(7).unwrap())
        .with_initial_fullnode_count(1)
        .add_network_test(ValidatorRebootStressTest {
            num_simultaneously: 2,
            down_time_secs: 5.0,
            pause_secs: 5.0,
        })
        .with_success_criteria(SuccessCriteria::new(2000).add_wait_for_catchup_s(600))
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 120.into();
        }))
}

fn apply_config_for_quorum_store_single_node(config: &mut NodeConfig) {
    config
        .consensus
        .quorum_store
        .back_pressure
        .dynamic_max_txn_per_s = 5500;
}

fn single_vfn_perf() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(1).unwrap())
        .with_initial_fullnode_count(1)
        .add_network_test(PerformanceBenchmark)
        .with_success_criteria(
            SuccessCriteria::new(5000)
                .add_no_restarts()
                .add_wait_for_catchup_s(240),
        )
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            apply_config_for_quorum_store_single_node(config);
        }))
}

fn network_bandwidth() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(8).unwrap())
        .add_network_test(NetworkBandwidthTest)
}

fn network_partition() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(10).unwrap())
        .add_network_test(NetworkPartitionTest)
        .with_success_criteria(
            SuccessCriteria::new(2500)
                .add_no_restarts()
                .add_wait_for_catchup_s(240),
        )
        .with_validator_override_node_config_fn(Arc::new(|config, _| {
            apply_config_for_quorum_store_single_node(config);
        }))
}

fn epoch_changer_performance() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(5).unwrap())
        .with_initial_fullnode_count(2)
        .add_network_test(PerformanceBenchmark)
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 60.into();
        }))
}

/// The config for running a validator join and leave test.
fn validators_join_and_leave() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(20).unwrap())
        .with_genesis_helm_config_fn(Arc::new(|helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = 60.into();
            helm_values["chain"]["allow_new_validators"] = true.into();
        }))
        .add_network_test(ValidatorJoinLeaveTest)
        .with_success_criteria(
            SuccessCriteria::new(5000)
                .add_no_restarts()
                .add_wait_for_catchup_s(240)
                .add_system_metrics_threshold(SYSTEM_12_CORES_10GB_THRESHOLD.clone())
                .add_chain_progress(RELIABLE_PROGRESS_THRESHOLD.clone()),
        )
}

/// Optimizes the state sync configs for throughput.
/// `max_chunk_size` is the maximum number of transactions to include in a chunk.
pub fn optimize_state_sync_for_throughput(node_config: &mut NodeConfig, max_chunk_size: u64) {
    let max_chunk_bytes = 40 * 1024 * 1024; // 10x the current limit (to prevent execution fallback)

    // Update the chunk sizes for the data client
    let data_client_config = &mut node_config.state_sync.aptos_data_client;
    data_client_config.max_transaction_chunk_size = max_chunk_size;
    data_client_config.max_transaction_output_chunk_size = max_chunk_size;

    // Update the chunk sizes for the storage service
    let storage_service_config = &mut node_config.state_sync.storage_service;
    storage_service_config.max_transaction_chunk_size = max_chunk_size;
    storage_service_config.max_transaction_output_chunk_size = max_chunk_size;

    // Update the chunk bytes for the storage service
    storage_service_config.max_network_chunk_bytes = max_chunk_bytes;
}

pub fn pre_release_suite() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(30).unwrap())
        .add_network_test(NetworkBandwidthTest)
}

pub fn chaos_test_suite(duration: Duration) -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(30).unwrap())
        .add_network_test(NetworkBandwidthTest)
        .add_network_test(ThreeRegionSameCloudSimulationTest)
        .add_network_test(NetworkLossTest)
        .with_success_criteria(
            SuccessCriteria::new(
                if duration > Duration::from_secs(1200) {
                    100
                } else {
                    1000
                },
            )
            .add_no_restarts()
            .add_system_metrics_threshold(SYSTEM_12_CORES_5GB_THRESHOLD.clone()),
        )
}

pub fn changing_working_quorum_test_helper(
    num_validators: usize,
    epoch_duration: usize,
    target_tps: usize,
    min_avg_tps: usize,
    apply_txn_outputs: bool,
    use_chain_backoff: bool,
    allow_errors: bool,
    test: ChangingWorkingQuorumTest,
) -> ForgeConfig {
    let config = ForgeConfig::default();
    let num_large_validators = test.num_large_validators;
    let max_down_nodes = test.max_down_nodes;
    config
        .with_initial_validator_count(NonZeroUsize::new(num_validators).unwrap())
        .with_initial_fullnode_count(
            if max_down_nodes == 0 {
                0
            } else {
                std::cmp::max(2, target_tps / 1000)
            },
        )
        .add_network_test(test)
        .with_genesis_helm_config_fn(Arc::new(move |helm_values| {
            helm_values["chain"]["epoch_duration_secs"] = epoch_duration.into();
            helm_values["genesis"]["validator"]["num_validators_with_larger_stake"] =
                num_large_validators.into();
        }))
        .with_validator_override_node_config_fn(Arc::new(move |config, _| {
            config.api.failpoints_enabled = true;
            let block_size = (target_tps / 4) as u64;

            config.consensus.max_sending_block_txns = block_size;
            config.consensus.max_receiving_block_txns = block_size;
            config.consensus.round_initial_timeout_ms = 500;
            config.consensus.round_timeout_backoff_exponent_base = 1.0;
            config.consensus.quorum_store_poll_time_ms = 100;
            config.consensus.rand_rb_config.backoff_policy_max_delay_ms = 1000;

            let mut min_block_txns = block_size;
            let mut chain_health_backoff = ConsensusConfig::default().chain_health_backoff;
            if use_chain_backoff {
                // Generally if we are stress testing the consensus, we don't want to slow it down.
                chain_health_backoff = vec![];
            } else {
                for (i, item) in chain_health_backoff.iter_mut().enumerate() {
                    // as we have lower TPS, make limits smaller
                    item.max_sending_block_txns_after_filtering_override =
                        (block_size / 2_u64.pow(i as u32 + 1)).max(2);
                    min_block_txns =
                        min_block_txns.min(item.max_sending_block_txns_after_filtering_override);
                    // as we have fewer nodes, make backoff triggered earlier:
                    item.backoff_if_below_participating_voting_power_percentage = 90 - i * 5;
                }
            }
            config.consensus.quorum_store.sender_max_batch_txns = min_block_txns as usize;
            config.consensus.quorum_store.receiver_max_batch_txns = min_block_txns as usize;

            config.consensus.chain_health_backoff = chain_health_backoff;

            // Override the syncing mode of all nodes to use transaction output syncing.
            // TODO(joshlind): remove me once we move back to output syncing by default.
            if apply_txn_outputs {
                state_sync_config_apply_transaction_outputs(&mut config.state_sync);
            }
        }))
        .with_fullnode_override_node_config_fn(Arc::new(move |config, _| {
            // Override the syncing mode of all nodes to use transaction output syncing.
            // TODO(joshlind): remove me once we move back to output syncing by default.
            if apply_txn_outputs {
                state_sync_config_execute_transactions(&mut config.state_sync);
            }
        }))
        .with_emit_job(
            EmitJobRequest::default()
                .mode(EmitJobMode::ConstTps { tps: target_tps })
                .transaction_mix(vec![
                    (TransactionTypeArg::CoinTransfer.materialize_default(), 80),
                    (
                        TransactionTypeArg::AccountGeneration.materialize_default(),
                        20,
                    ),
                ]),
        )
        .with_success_criteria({
            let success_criteria = SuccessCriteria::new(min_avg_tps)
                .add_no_restarts()
                .add_wait_for_catchup_s(30)
                .add_chain_progress({
                    let max_no_progress_secs = if max_down_nodes == 0 {
                        // very aggressive if no nodes are expected to be down
                        3.0
                    } else if max_down_nodes * 3 + 1 + 2 < num_validators {
                        // number of down nodes is at least 2 below the quorum limit, so
                        // we can still be reasonably aggqressive
                        15.0
                    } else {
                        // number of down nodes is close to the quorum limit, so
                        // make a check a bit looser, as state sync might be required
                        // to get the quorum back.
                        40.0
                    };
                    StateProgressThreshold {
                        max_non_epoch_no_progress_secs: max_no_progress_secs,
                        max_epoch_no_progress_secs: max_no_progress_secs,
                        max_non_epoch_round_gap: 60,
                        max_epoch_round_gap: 60,
                    }
                });

            // If errors are allowed, overwrite the success criteria
            if allow_errors {
                success_criteria.allow_errors()
            } else {
                success_criteria
            }
        })
}

fn quorum_store_reconfig_enable_test() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(20).unwrap())
        .with_initial_fullnode_count(20)
        .add_network_test(QuorumStoreOnChainEnableTest {})
        .with_success_criteria(
            SuccessCriteria::new(5000)
                .add_no_restarts()
                .add_wait_for_catchup_s(240)
                .add_system_metrics_threshold(SYSTEM_12_CORES_10GB_THRESHOLD.clone())
                .add_chain_progress(RELIABLE_PROGRESS_THRESHOLD.clone()),
        )
}

/// A simple test that runs the swarm forever. This is useful for
/// local testing (e.g., deploying a local swarm and interacting
/// with it).
#[derive(Debug)]
pub(crate) struct RunForever;

impl Test for RunForever {
    fn name(&self) -> &'static str {
        "run_forever"
    }
}

#[async_trait::async_trait]
impl AptosTest for RunForever {
    async fn run<'t>(&self, _ctx: &mut AptosContext<'t>) -> Result<()> {
        println!("The network has been deployed. Hit Ctrl+C to kill this, otherwise it will run forever.");
        let keep_running = Arc::new(AtomicBool::new(true));
        while keep_running.load(Ordering::Acquire) {
            thread::park();
        }
        Ok(())
    }
}

//TODO Make public test later
#[derive(Debug)]
pub(crate) struct GetMetadata;

impl Test for GetMetadata {
    fn name(&self) -> &'static str {
        "get_metadata"
    }
}

impl AdminTest for GetMetadata {
    fn run(&self, ctx: &mut AdminContext<'_>) -> Result<()> {
        let client = ctx.rest_client();
        let runtime = Runtime::new().unwrap();
        runtime.block_on(client.get_aptos_version()).unwrap();
        runtime.block_on(client.get_ledger_information()).unwrap();

        Ok(())
    }
}

pub async fn check_account_balance(
    client: &RestClient,
    account_address: AccountAddress,
    expected: u64,
) -> Result<()> {
    let balance = client
        .view_apt_account_balance(account_address)
        .await?
        .into_inner();
    assert_eq!(balance, expected);

    Ok(())
}

#[derive(Debug)]
pub(crate) struct FundAccount;

impl Test for FundAccount {
    fn name(&self) -> &'static str {
        "fund_account"
    }
}

#[async_trait::async_trait]
impl AptosTest for FundAccount {
    async fn run<'t>(&self, ctx: &mut AptosContext<'t>) -> Result<()> {
        let client = ctx.client();

        let account = ctx.random_account();
        let amount = 1000;
        ctx.create_user_account(account.public_key()).await?;
        ctx.mint(account.address(), amount).await?;
        check_account_balance(&client, account.address(), amount).await?;

        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct TransferCoins;

impl Test for TransferCoins {
    fn name(&self) -> &'static str {
        "transfer_coins"
    }
}

#[async_trait::async_trait]
impl AptosTest for TransferCoins {
    async fn run<'t>(&self, ctx: &mut AptosContext<'t>) -> Result<()> {
        let client = ctx.client();
        let payer = ctx.random_account();
        let payee = ctx.random_account();
        ctx.create_user_account(payer.public_key()).await?;
        ctx.create_user_account(payee.public_key()).await?;
        ctx.mint(payer.address(), 10000).await?;
        check_account_balance(&client, payer.address(), 10000).await?;

        let transfer_txn = payer.sign_with_transaction_builder(
            ctx.aptos_transaction_factory()
                .payload(aptos_stdlib::aptos_coin_transfer(payee.address(), 10)),
        );
        client.submit_and_wait(&transfer_txn).await?;
        check_account_balance(&client, payee.address(), 10).await?;

        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct RestartValidator;

impl Test for RestartValidator {
    fn name(&self) -> &'static str {
        "restart_validator"
    }
}

#[async_trait]
impl NetworkTest for RestartValidator {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let mut ctx_locker = ctx.ctx.lock().await;
        let ctx = ctx_locker.deref_mut();
        let swarm = ctx.swarm.read().await;
        let node = swarm.validators().next().unwrap();
        node.health_check().await.expect("node health check failed");
        node.stop().await.unwrap();
        println!("Restarting node {}", node.peer_id());
        node.start().await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        node.health_check().await.expect("node health check failed");
        Ok(())
    }
}

pub(crate) fn setup_test() -> ForgeConfig {
    ForgeConfig::default()
        .with_initial_validator_count(NonZeroUsize::new(1).unwrap())
        .with_initial_fullnode_count(1)
        .add_network_test(ForgeSetupTest)
}

pub(crate) fn reconfiguration_test() -> ForgeConfig {
    ForgeConfig::default().add_network_test(ReconfigurationTest)
}

#[derive(Debug)]
pub(crate) struct EmitTransaction;

impl Test for EmitTransaction {
    fn name(&self) -> &'static str {
        "emit_transaction"
    }
}

#[async_trait]
impl NetworkTest for EmitTransaction {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let mut ctx_locker = ctx.ctx.lock().await;
        let ctx = ctx_locker.deref_mut();
        let duration = Duration::from_secs(10);
        let all_validators = ctx
            .swarm
            .read()
            .await
            .validators()
            .map(|v| v.peer_id())
            .collect::<Vec<_>>();
        let stats = generate_traffic(ctx, &all_validators, duration)
            .await
            .unwrap();
        ctx.report.report_txn_stats(self.name().to_string(), &stats);
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Delay {
    pub(crate) seconds: u64,
}

impl Delay {
    pub(crate) fn new(seconds: u64) -> Self {
        Self { seconds }
    }
}

impl Test for Delay {
    fn name(&self) -> &'static str {
        "delay"
    }
}

#[async_trait]
impl NetworkTest for Delay {
    async fn run<'a>(&self, _ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        info!("forge sleep {}", self.seconds);
        tokio::time::sleep(Duration::from_secs(self.seconds)).await;
        Ok(())
    }
}

pub(crate) fn gather_metrics() -> ForgeConfig {
    ForgeConfig::default()
        .add_network_test(GatherMetrics)
        .add_network_test(Delay::new(180))
        .add_network_test(GatherMetrics)
}

#[derive(Debug)]
pub(crate) struct GatherMetrics;

impl Test for GatherMetrics {
    fn name(&self) -> &'static str {
        "gather_metrics"
    }
}

#[async_trait]
impl NetworkTest for GatherMetrics {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let mut ctx_locker = ctx.ctx.lock().await;
        let ctx = ctx_locker.deref_mut();
        gather_metrics_one(ctx).await;
        Ok(())
    }
}

async fn gather_metrics_one(ctx: &NetworkContext<'_>) {
    let handle = ctx.runtime.handle();
    let outdir = Path::new("/tmp");
    let mut gets = FuturesUnordered::new();
    let now = chrono::prelude::Utc::now()
        .format("%Y%m%d_%H%M%S")
        .to_string();
    {
        let swarm = ctx.swarm.read().await;
        for val in swarm.validators() {
            let mut url = val.inspection_service_endpoint();
            let valname = val.peer_id().to_string();
            url.set_path("metrics");
            let fname = format!("{}.{}.metrics", now, valname);
            let outpath: PathBuf = outdir.join(fname);
            let th = handle.spawn(gather_metrics_to_file(url, outpath));
            gets.push(th);
        }
    }
    // join all the join handles
    while !gets.is_empty() {
        select! {
            _ = gets.next() => {}
        }
    }
}

pub(crate) async fn gather_metrics_to_file(url: Url, outpath: PathBuf) {
    let client = reqwest::Client::new();
    match client.get(url).send().await {
        Ok(response) => {
            let url = response.url().clone();
            let status = response.status();
            if status.is_success() {
                match response.text().await {
                    Ok(text) => match std::fs::write(outpath, text) {
                        Ok(_) => {},
                        Err(err) => {
                            info!("could not write metrics: {}", err);
                        },
                    },
                    Err(err) => {
                        info!("bad metrics GET: {} -> {}", url, err);
                    },
                }
            } else {
                info!("bad metrics GET: {} -> {}", url, status);
            }
        },
        Err(err) => {
            info!("bad metrics GET: {}", err);
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_it_bls_control_differs_only_in_engine_selection() {
        let configs = |name: &str| {
            let suite = get_ungrouped_test(name, Duration::from_secs(390)).unwrap();
            let mut nodes = serde_yaml::Value::Mapping(Default::default());
            let mut genesis = nodes.clone();
            suite.build_node_helm_config_fn(false).unwrap()(&mut nodes);
            suite.genesis_helm_config_fn.as_ref().unwrap()(&mut genesis);
            (nodes, genesis)
        };
        let (control, genesis) = configs("simple_it_40_bls");
        let (mut test, test_genesis) = configs("simple_it_40");
        assert_eq!(genesis, test_genesis);
        assert_eq!(
            configs("simple_it_40_bls_healthy"),
            (control.clone(), genesis.clone())
        );
        assert_eq!(
            configs("simple_it_40_healthy"),
            (test.clone(), test_genesis.clone())
        );
        for (suite, baseline) in [
            ("simple_it_40_bls_ceiling", &control),
            ("simple_it_40_ceiling", &test),
            ("simple_it_40_bls_rotation", &control),
            ("simple_it_40_rotation", &test),
        ] {
            let (nodes, ceiling_genesis) = configs(suite);
            let mut expected = baseline.clone();
            expected["validator"]["config"]["consensus"]["quorum_store"]["db_quota"] =
                (CEILING_DB_QUOTA as u64).into();
            assert_eq!(nodes, expected);
            assert_eq!(ceiling_genesis, genesis);
        }
        for suite in ["simple_it_40_bls_rotation", "simple_it_40_rotation"] {
            let (mut expected, expected_genesis) = configs(suite);
            for component in ["aptos_data_client", "storage_service"] {
                expected["validator"]["config"]["state_sync"][component]
                    ["max_transaction_output_chunk_size"] = 4000u64.into();
            }
            assert_eq!(
                configs(&format!("{suite}_4k")),
                (expected.clone(), expected_genesis.clone())
            );
            expected["validator"]["config"]["state_sync"]["aptos_data_client"]
                ["data_multi_fetch_config"]["max_peers_for_multi_fetch"] = 2u64.into();
            assert_eq!(
                configs(&format!("{suite}_4k_two_peers")),
                (expected, expected_genesis)
            );
        }
        let (mut disabled, _) = configs("simple_it_40_no_opt");
        let flag =
            &mut disabled["validator"]["config"]["consensus"]["enable_optimistic_proposal_tx"];
        assert_eq!(flag.as_bool(), Some(false));
        *flag = true.into();
        assert_eq!(disabled, test);
        let consensus = &mut test["validator"]["config"]["consensus"];
        assert_eq!(consensus["simple_it_proven_batches"].as_bool(), Some(true));
        assert_eq!(
            consensus["quorum_store"]["enable_opt_quorum_store"].as_bool(),
            Some(false)
        );
        assert_eq!(
            consensus
                .as_mapping_mut()
                .unwrap()
                .remove(&serde_yaml::Value::from("simple_it_checkpoint_blocks"))
                .unwrap()
                .as_u64(),
            Some(8)
        );
        assert_eq!(control, test);
    }

    #[test]
    fn simple_it_isolated_helm_config() {
        for (name, interval) in [
            ("simple_it_40", 8),
            ("simple_it_40_healthy", 8),
            ("simple_it_40_16", 16),
        ] {
            let suite = get_ungrouped_test(name, Duration::from_secs(390)).unwrap();
            let mut values = serde_yaml::Value::Mapping(Default::default());
            suite.build_node_helm_config_fn(false).unwrap()(&mut values);
            let config = &values["validator"]["config"]["consensus"];
            assert_eq!(
                config["quorum_store"]["batch_expiration_buffer_secs"].as_u64(),
                Some(600)
            );
            assert_eq!(
                config["simple_it_checkpoint_blocks"].as_u64(),
                Some(interval)
            );
            assert_eq!(
                config["max_sending_block_txns_after_filtering"].as_u64(),
                Some(6000)
            );
            assert_eq!(
                config["quorum_store"]["enable_opt_quorum_store"].as_bool(),
                Some(false)
            );
        }
    }

    #[test]
    fn falcon_execution_limits_are_disabled_only_for_treatment() {
        let control = pq_slim_delayed_proof_test(true);
        let treatment = pq_slim_no_execution_limits_test(true);
        let mut control_genesis = serde_yaml::Value::Mapping(Default::default());
        let mut treatment_genesis = control_genesis.clone();
        control.genesis_helm_config_fn.as_ref().unwrap()(&mut control_genesis);
        treatment.genesis_helm_config_fn.as_ref().unwrap()(&mut treatment_genesis);
        let execution = |values: &serde_yaml::Value| -> OnChainExecutionConfig {
            serde_yaml::from_value(values["chain"]["on_chain_execution_config"].clone()).unwrap()
        };
        let control_execution = execution(&control_genesis);
        let treatment_execution = execution(&treatment_genesis);
        assert!(control_execution.enable_per_block_gas_limit());
        assert!(!treatment_execution.enable_per_block_gas_limit());
        assert!(matches!(
            treatment_execution.block_gas_limit_type(),
            BlockGasLimitType::NoLimit
        ));
        let OnChainExecutionConfig::V7(mut expected_execution) = control_execution else {
            panic!("Expected V7 genesis execution config");
        };
        expected_execution.block_gas_limit_type = BlockGasLimitType::NoLimit;
        expected_execution.enable_per_block_gas_limit = false;
        control_genesis["chain"]["on_chain_execution_config"] =
            serde_yaml::to_value(OnChainExecutionConfig::V7(expected_execution)).unwrap();
        assert_eq!(control_genesis, treatment_genesis);

        let mut control_values = serde_yaml::Value::Mapping(Default::default());
        let mut treatment_values = control_values.clone();
        control.build_node_helm_config_fn(false).unwrap()(&mut control_values);
        treatment.build_node_helm_config_fn(false).unwrap()(&mut treatment_values);
        let consensus = &mut control_values["validator"]["config"]["consensus"];
        assert!(consensus["execution_backpressure"]["gas_limit"].is_mapping());
        assert!(consensus["execution_backpressure"]["txn_limit"].is_mapping());
        consensus["execution_backpressure"] = serde_yaml::Value::Mapping(Default::default());
        assert_eq!(control_values, treatment_values);

        let config: ConsensusConfig =
            serde_yaml::from_value(treatment_values["validator"]["config"]["consensus"].clone())
                .unwrap();
        let backpressure = config.execution_backpressure.unwrap();
        assert!(backpressure.gas_limit.is_none());
        assert!(backpressure.txn_limit.is_none());
        // A proposal gets a truncation limit only if its effective transaction
        // budget falls below this floor. All enabled proposal-budget paths stay above it.
        let floor = config.min_max_txns_in_block_after_filtering_from_backpressure;
        assert!(floor >= config.quorum_store.receiver_max_batch_txns as u64);
        assert!(config.chain_health_backoff.is_empty());
        assert!(config.max_sending_block_txns_after_filtering >= floor);
        assert!(config.max_sending_opt_block_txns_after_filtering >= floor);
        assert!(config
            .pipeline_backpressure
            .iter()
            .all(|backoff| backoff.max_sending_block_txns_after_filtering_override >= floor));
    }

    #[test]
    fn paced_falcon_proof_delay_changes_only_validator_proof_delay() {
        let render = |suite| {
            let suite = get_ungrouped_test(suite, Duration::from_secs(390)).unwrap();
            let mut values = serde_yaml::Value::Mapping(Default::default());
            suite.build_node_helm_config_fn(false).unwrap()(&mut values);
            values
        };
        let mut expected = render("pq_slim_paced_max_load_falcon_2_block_6000");
        expected["validator"]["config"]["consensus"]["quorum_store"]["proof_broadcast_delay_ms"] =
            500.into();
        let actual = render("pq_slim_paced_max_load_falcon_2_block_6000_proof_delay_500ms");
        assert_eq!(actual, expected);
    }

    #[test]
    fn delayed_qs_vote_replaces_proof_delay_in_falcon_suite() {
        let render = |suite: ForgeConfig| {
            let mut values = serde_yaml::Value::Mapping(Default::default());
            suite.build_node_helm_config_fn(false).unwrap()(&mut values);
            values
        };
        let mut expected = render(pq_slim_no_execution_limits_test(true));
        let quorum_store = &mut expected["validator"]["config"]["consensus"]["quorum_store"];
        // The Helm override omits values equal to the base configuration.
        quorum_store
            .as_mapping_mut()
            .unwrap()
            .remove(&"proof_broadcast_delay_ms".into());
        for (name, vote_delay_ms) in [
            ("pq_slim_paced_falcon_immediate_qs_vote", 0_u64),
            ("pq_slim_paced_falcon_delayed_qs_vote_750ms", 750),
            ("pq_slim_paced_falcon_delayed_qs_vote", 1_500),
        ] {
            let mut expected = expected.clone();
            let consensus = &mut expected["validator"]["config"]["consensus"];
            if vote_delay_ms == 0 {
                consensus
                    .as_mapping_mut()
                    .unwrap()
                    .remove(&"quorum_store".into());
            } else {
                consensus["quorum_store"]["batch_vote_delay_ms"] = vote_delay_ms.into();
            }
            let actual = render(get_ungrouped_test(name, Duration::from_secs(390)).unwrap());
            assert_eq!(actual, expected);
            let consensus: ConsensusConfig =
                serde_yaml::from_value(actual["validator"]["config"]["consensus"].clone()).unwrap();
            assert_eq!(consensus.quorum_store.proof_broadcast_delay_ms, 0);
            assert_eq!(consensus.quorum_store.batch_vote_delay_ms, vote_delay_ms);
        }
    }

    #[test]
    fn paced_falcon_large_block_helm_config() {
        let suite = get_ungrouped_test(
            "pq_slim_paced_max_load_falcon_2_block_6000",
            Duration::from_secs(390),
        )
        .unwrap();
        let mut values = serde_yaml::Value::Mapping(Default::default());
        suite.build_node_helm_config_fn(false).unwrap()(&mut values);
        let consensus = &values["validator"]["config"]["consensus"];
        assert_eq!(consensus["max_sending_block_txns"].as_u64(), Some(12_000));
        assert_eq!(consensus["max_receiving_block_txns"].as_u64(), Some(24_000));
        assert_eq!(
            consensus["max_sending_block_txns_after_filtering"].as_u64(),
            Some(6_000)
        );
        assert_eq!(
            consensus["max_sending_opt_block_txns_after_filtering"].as_u64(),
            Some(6_000)
        );
        assert_eq!(
            consensus["execution_backpressure"]["txn_limit"]["min_calibrated_txns_per_block"]
                .as_u64(),
            Some(6_000)
        );
    }
}
