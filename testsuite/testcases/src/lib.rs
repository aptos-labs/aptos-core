// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

pub mod chunky_dkg_quorum_loss_test;
pub mod compatibility_test;
pub mod consensus_reliability_tests;
pub mod dag_onchain_enable_test;
pub mod forge_setup_test;
pub mod framework_upgrade;
pub mod fullnode_reboot_stress_test;
pub mod load_vs_perf_benchmark;
pub mod modifiers;
pub mod multi_region_network_test;
pub mod network_bandwidth_test;
pub mod network_loss_test;
pub mod network_partition_test;
pub mod partial_nodes_down_test;
pub mod performance_test;
pub mod public_fullnode_performance;
pub mod quorum_store_onchain_enable_test;
pub mod reconfiguration_test;
pub mod remote_emitters_test;
pub mod skewed_load_test;
pub mod state_sync_performance;
pub mod three_region_simulation_test;
pub mod transaction_tracing_test;
pub mod twin_validator_test;
pub mod two_traffics_test;
pub mod validator_join_leave_test;
pub mod validator_reboot_stress_test;

use anyhow::Context;
use aptos_forge::{
    prometheus_metrics::{fetch_latency_breakdown, LatencyBreakdown},
    wait_for_clients_to_be_txn_ready, EmitJob, EmitJobRequest, NetworkContext,
    NetworkContextSynchronizer, NetworkTest, NodeExt, Result, Swarm, SwarmExt, Test, TestReport,
    TxnEmitter, TxnStats, Version,
};
use aptos_logger::warn;
use aptos_rest_client::Client as RestClient;
use aptos_sdk::{transaction_builder::TransactionFactory, types::PeerId};
use async_trait::async_trait;
use futures::future::join_all;
use log::info;
use rand::{rngs::StdRng, SeedableRng};
use std::{
    borrow::Cow,
    fmt::Write,
    ops::DerefMut,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::runtime::{Handle, Runtime};

const DEFAULT_REST_CLIENT_TIMEOUT_SECS: u64 = 30;
pub const WARMUP_DURATION_FRACTION: f32 = 0.07;
pub const COOLDOWN_DURATION_FRACTION: f32 = 0.04;

/// Bounds for the txn-ready probe used before emitting load against a chosen client set.
/// The timestamp bound is the load-bearing check (catches PFNs that haven't peered or
/// validators that just restarted); the version bound is a sanity check that the chosen
/// clients agree with each other. The overall timeout caps how long we'll wait.
const TXN_READY_MAX_LAG_VERSIONS: u64 = 1_000;
const TXN_READY_MAX_TIMESTAMP_LAG: Duration = Duration::from_secs(30);
const TXN_READY_TIMEOUT: Duration = Duration::from_secs(120);

async fn batch_update(
    ctx: &mut NetworkContext<'_>,
    validators_to_update: &[PeerId],
    version: &Version,
) -> Result<()> {
    for validator in validators_to_update {
        ctx.swarm
            .write()
            .await
            .upgrade_validator(*validator, version)
            .await?;
    }

    ctx.swarm.read().await.health_check().await?;
    let deadline = Instant::now() + Duration::from_secs(60);
    for validator in validators_to_update {
        ctx.swarm
            .read()
            .await
            .validator(*validator)
            .unwrap()
            .wait_until_healthy(deadline)
            .await?;
    }

    Ok(())
}

async fn batch_update_gradually(
    ctxa: NetworkContextSynchronizer<'_>,
    validators_to_update: &[PeerId],
    version: &Version,
    wait_until_healthy: bool,
    delay: Duration,
    max_wait: Duration,
) -> Result<()> {
    for validator in validators_to_update {
        info!("batch_update_gradually upgrade start: {}", validator);
        {
            ctxa.ctx
                .lock()
                .await
                .swarm
                .write()
                .await
                .upgrade_validator(*validator, version)
                .await?;
        }
        if wait_until_healthy {
            info!("batch_update_gradually upgrade waiting: {}", validator);
            let deadline = Instant::now() + max_wait;
            ctxa.ctx
                .lock()
                .await
                .swarm
                .read()
                .await
                .validator(*validator)
                .unwrap()
                .wait_until_healthy(deadline)
                .await?;
            info!("batch_update_gradually upgrade healthy: {}", validator);
        }
        if !delay.is_zero() {
            info!("batch_update_gradually upgrade delay: {:?}", delay);
            tokio::time::sleep(delay).await;
        }
        info!("batch_update_gradually upgrade done: {}", validator);
    }

    ctxa.ctx
        .lock()
        .await
        .swarm
        .read()
        .await
        .health_check()
        .await?;

    Ok(())
}

pub async fn create_emitter_and_request(
    swarm: Arc<tokio::sync::RwLock<Box<dyn Swarm>>>,
    mut emit_job_request: EmitJobRequest,
    clients: Vec<RestClient>,
    rng: StdRng,
) -> Result<(TxnEmitter, EmitJobRequest)> {
    let chain_info = swarm.read().await.chain_info();
    let transaction_factory = TransactionFactory::new(chain_info.chain_id);
    let rest_cli = swarm
        .read()
        .await
        .validators()
        .next()
        .unwrap()
        .rest_client();
    let emitter = TxnEmitter::new(transaction_factory, rng, rest_cli);

    emit_job_request = emit_job_request.rest_clients(clients);
    Ok((emitter, emit_job_request))
}

pub fn traffic_emitter_runtime() -> Result<Runtime> {
    let runtime = aptos_runtimes::spawn_named_runtime("emitter".into(), Some(64));
    Ok(runtime)
}

pub async fn generate_traffic(
    ctx: &mut NetworkContext<'_>,
    nodes: &[PeerId],
    duration: Duration,
) -> Result<TxnStats> {
    let emit_job_request = ctx.emit_job.clone();
    let rng = SeedableRng::from_rng(ctx.core().rng())?;
    let clients = ctx
        .swarm
        .read()
        .await
        .get_clients_for_peers(nodes, Duration::from_secs(DEFAULT_REST_CLIENT_TIMEOUT_SECS));
    wait_for_clients_to_be_txn_ready(
        &clients,
        TXN_READY_MAX_LAG_VERSIONS,
        TXN_READY_MAX_TIMESTAMP_LAG,
        TXN_READY_TIMEOUT,
    )
    .await
    .context("wait for traffic clients to be txn-ready")?;
    let (emitter, emit_job_request) =
        create_emitter_and_request(ctx.swarm.clone(), emit_job_request, clients, rng).await?;

    let stats = emitter
        .emit_txn_for(
            ctx.swarm.read().await.chain_info().root_account,
            emit_job_request,
            duration,
        )
        .await?;

    Ok(stats)
}

#[derive(Debug)]
pub enum LoadDestination {
    AllNodes,
    AllValidators,
    AllFullnodes,
    // Send to AllFullnodes, if any exist, otherwise to AllValidators
    FullnodesOtherwiseValidators,
    // Send to PFNs if any exist, otherwise AllFullnodes, otherwise AllValidators
    PfnsOtherwiseFullnodesOtherwiseValidators,
    Peers(Vec<PeerId>),
    /// Sends `top_share_pct` percent of the load to the first `num_top` validators by index,
    /// and the rest to the other validators. On mainnet, a few validators get most user
    /// transactions, so they author most quorum store batches.
    SkewedValidators {
        num_top: usize,
        top_share_pct: usize,
    },
}

/// Repeats each top client so that the top clients get about `top_share_pct` percent of the
/// emitter workers. The emitter gives worker `i` the client at `i % clients.len()`, so the
/// list interleaves the clients (smooth weighted round robin): every prefix keeps the shares.
fn skewed_clients<T: Clone>(clients: Vec<T>, num_top: usize, top_share_pct: usize) -> Vec<T> {
    let num_others = clients.len().saturating_sub(num_top);
    if num_top == 0 || num_others == 0 || top_share_pct == 0 {
        return clients;
    }
    if top_share_pct >= 100 {
        return clients.into_iter().take(num_top).collect();
    }
    let top_weight = ((top_share_pct * num_others) as f64
        / ((100 - top_share_pct) * num_top) as f64)
        .round()
        .max(1.0) as i64;
    let weights: Vec<i64> = (0..clients.len())
        .map(|i| if i < num_top { top_weight } else { 1 })
        .collect();
    let total: i64 = weights.iter().sum();
    let mut current = vec![0i64; clients.len()];
    let mut ordered = Vec::with_capacity(total as usize);
    for _ in 0..total {
        for (current, weight) in current.iter_mut().zip(&weights) {
            *current += weight;
        }
        let (best, _) = current
            .iter()
            .enumerate()
            .max_by_key(|(index, current)| (**current, std::cmp::Reverse(*index)))
            .expect("clients are not empty");
        current[best] -= total;
        ordered.push(clients[best].clone());
    }
    ordered
}

impl LoadDestination {
    pub async fn get_destination_clients(
        self,
        swarm: Arc<tokio::sync::RwLock<Box<dyn Swarm>>>,
    ) -> Vec<RestClient> {
        // Collect validator and fullnode clients
        let client_timeout = Duration::from_secs(DEFAULT_REST_CLIENT_TIMEOUT_SECS);
        let (all_validator_clients, all_fullnode_clients) = {
            let swarm_lock = swarm.read().await;
            let validator_clients = swarm_lock
                .validators()
                .map(|v| v.rest_client_with_timeout(client_timeout))
                .collect::<Vec<_>>();
            let fullnode_clients = swarm_lock
                .full_nodes()
                .map(|f| f.rest_client_with_timeout(client_timeout))
                .collect::<Vec<_>>();
            (validator_clients, fullnode_clients)
        };

        // Determine the clients based on the specified destination
        info!(
            "Load destination: {:?}, validator clients found: {:?}, fullnode clients found: {:?}",
            self, all_validator_clients, all_fullnode_clients
        );

        match self {
            LoadDestination::AllNodes => [all_validator_clients, all_fullnode_clients].concat(),
            LoadDestination::AllValidators => all_validator_clients,
            LoadDestination::AllFullnodes => all_fullnode_clients,
            LoadDestination::FullnodesOtherwiseValidators => {
                if all_fullnode_clients.is_empty() {
                    all_validator_clients
                } else {
                    all_fullnode_clients
                }
            },
            LoadDestination::Peers(peers) => swarm
                .read()
                .await
                .get_clients_for_peers(&peers, client_timeout),
            LoadDestination::SkewedValidators {
                num_top,
                top_share_pct,
            } => skewed_clients(all_validator_clients, num_top, top_share_pct),
            LoadDestination::PfnsOtherwiseFullnodesOtherwiseValidators => {
                // Get the PFN clients
                let pfn_clients = swarm
                    .read()
                    .await
                    .get_pfn_rest_clients(client_timeout)
                    .await;
                info!("PFN destination clients found: {:?}", pfn_clients);

                // Determine the clients based on the specified destination
                if !pfn_clients.is_empty() {
                    pfn_clients
                } else if !all_fullnode_clients.is_empty() {
                    all_fullnode_clients
                } else {
                    all_validator_clients
                }
            },
        }
    }
}

#[async_trait]
pub trait NetworkLoadTest: Test {
    async fn setup<'a>(&self, _ctx: &mut NetworkContext<'a>) -> Result<LoadDestination> {
        Ok(LoadDestination::FullnodesOtherwiseValidators)
    }

    // Load is started before this function is called, and stops after this function returns.
    // Expected duration is passed into this function, expecting this function to take that much
    // time to finish. How long this function takes will dictate how long the actual test lasts.
    async fn test(
        &self,
        _swarm: Arc<tokio::sync::RwLock<Box<dyn Swarm>>>,
        _report: &mut TestReport,
        duration: Duration,
    ) -> Result<()> {
        tokio::time::sleep(duration).await;
        Ok(())
    }

    async fn finish<'a>(&self, _ctx: &mut NetworkContext<'a>) -> Result<()> {
        Ok(())
    }
}

#[async_trait]
impl NetworkTest for dyn NetworkLoadTest {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let mut ctx_locker = ctx.ctx.lock().await;
        let ctx = ctx_locker.deref_mut();
        let start_timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("Time went backwards")
            .as_secs();
        let (start_version, _) = ctx
            .swarm
            .read()
            .await
            .get_client_with_newest_ledger_version()
            .await
            .context("no clients replied for start version")?;
        let emit_job_request = ctx.emit_job.clone();
        let duration = ctx.global_duration;
        let stats_by_phase = self
            .network_load_test(
                ctx,
                emit_job_request,
                duration,
                WARMUP_DURATION_FRACTION,
                COOLDOWN_DURATION_FRACTION,
                None,
            )
            .await?;

        let phased = stats_by_phase.len() > 1;
        for (phase, phase_stats) in stats_by_phase.iter().enumerate() {
            let test_name = if phased {
                format!("{}_phase_{}", self.name(), phase)
            } else {
                self.name().to_string()
            };
            ctx.report
                .report_txn_stats(test_name, &phase_stats.emitter_stats);
            ctx.report.report_text(format!(
                "Latency breakdown for phase {}: {:?}",
                phase,
                phase_stats
                    .latency_breakdown
                    .keys()
                    .into_iter()
                    .map(|slice| {
                        let slice_samples = phase_stats
                            .latency_breakdown
                            .get_samples(&slice)
                            .expect("Could not get samples");
                        format!(
                            "{:?}: max: {:.3}, avg: {:.3}",
                            slice,
                            slice_samples.max_sample(),
                            slice_samples.avg_sample()
                        )
                    })
                    .collect::<Vec<_>>()
            ));
        }

        let end_timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("Time went backwards")
            .as_secs();
        let (end_version, _) = ctx
            .swarm
            .read()
            .await
            .get_client_with_newest_ledger_version()
            .await
            .context("no clients replied for end version")?;

        self.finish(ctx).await.context("finish NetworkLoadTest ")?;

        for phase_stats in stats_by_phase.into_iter() {
            ctx.check_for_success(
                &phase_stats.emitter_stats,
                phase_stats.actual_duration,
                &phase_stats.latency_breakdown,
                start_timestamp as i64,
                end_timestamp as i64,
                start_version,
                end_version,
            )
            .await
            .context("check for success")?;
        }

        Ok(())
    }
}

pub async fn create_buffered_load(
    swarm: Arc<tokio::sync::RwLock<Box<dyn Swarm>>>,
    clients_to_send_load_to: Vec<RestClient>,
    emit_job_request: EmitJobRequest,
    duration: Duration,
    warmup_duration_fraction: f32,
    cooldown_duration_fraction: f32,
    mut inner_test_and_report: Option<(&dyn NetworkLoadTest, &mut TestReport)>,
    mut synchronized_with_job: Option<&mut EmitJob>,
) -> Result<Vec<LoadTestPhaseStats>> {
    // Generate some traffic
    let clients = clients_to_send_load_to.clone();
    wait_for_clients_to_be_txn_ready(
        &clients,
        TXN_READY_MAX_LAG_VERSIONS,
        TXN_READY_MAX_TIMESTAMP_LAG,
        TXN_READY_TIMEOUT,
    )
    .await
    .context("wait for load clients to be txn-ready")?;
    let (mut emitter, emit_job_request) = create_emitter_and_request(
        swarm.clone(),
        emit_job_request,
        clients_to_send_load_to,
        StdRng::from_entropy(),
    )
    .await
    .context("create emitter")?;

    let mut stats_tracking_phases = emit_job_request.get_num_phases();
    assert!(stats_tracking_phases > 0 && stats_tracking_phases != 2);
    if stats_tracking_phases == 1 {
        stats_tracking_phases = 3;
    }

    info!("Starting emitting txns for {}s", duration.as_secs());
    let job_init_timer = Instant::now();
    let mut job = emitter
        .start_job(
            swarm.read().await.chain_info().root_account,
            emit_job_request,
            stats_tracking_phases,
        )
        .await
        .context("start emitter job")?;
    let job_setup_duration = job_init_timer.elapsed();

    info!(
        "Emitter setup took {}s. Reducing from total duration of {}s",
        job_setup_duration.as_secs(),
        duration.as_secs(),
    );
    let duration = if duration > job_setup_duration {
        duration.saturating_sub(job_setup_duration)
    } else {
        warn!(
            "Setup took too long: {}s. Not enough test time left from total duration {}s",
            job_setup_duration.as_secs(),
            duration.as_secs()
        );
        Duration::from_secs(60)
    };

    let total_start = PhaseTimingStart::now();

    let warmup_duration = duration.mul_f32(warmup_duration_fraction);
    let cooldown_duration = duration.mul_f32(cooldown_duration_fraction);
    let test_duration = duration - warmup_duration - cooldown_duration;
    let phase_duration = test_duration.div_f32((stats_tracking_phases - 2) as f32);

    job = job.periodic_stat_forward(warmup_duration, 60).await;
    info!("{}s warmup finished", warmup_duration.as_secs());

    if let Some(job) = synchronized_with_job.as_mut() {
        job.start_next_phase()
    }

    let mut phase_timing = Vec::new();
    let mut phase_start_network_state = Vec::new();
    let test_start = Instant::now();
    for i in 0..stats_tracking_phases - 2 {
        phase_start_network_state.push(NetworkState::new(&clients).await);
        job.start_next_phase();

        if i > 0 {
            info!(
                "Starting test phase {} out of {}",
                i,
                stats_tracking_phases - 2,
            );
        }
        let phase_start = PhaseTimingStart::now();

        let join_stats = Handle::current().spawn(job.periodic_stat_forward(phase_duration, 60));
        if let Some((inner_test, context)) = inner_test_and_report.as_mut() {
            inner_test
                .test(swarm.clone(), context, phase_duration)
                .await
                .context("test NetworkLoadTest")?;
        }
        job = join_stats.await.context("join stats")?;
        phase_timing.push(phase_start.elapsed());
    }
    let actual_test_duration = test_start.elapsed();
    info!(
        "{}s test finished after {}s",
        test_duration.as_secs(),
        actual_test_duration.as_secs()
    );

    phase_start_network_state.push(NetworkState::new(&clients).await);
    job.start_next_phase();
    if let Some(job) = synchronized_with_job.as_mut() {
        job.start_next_phase()
    }
    let cooldown_start = Instant::now();

    let cooldown_used = cooldown_start.elapsed();
    if cooldown_used < cooldown_duration {
        job = job
            .periodic_stat_forward(cooldown_duration - cooldown_used, 60)
            .await;
    }
    info!("{}s cooldown finished", cooldown_duration.as_secs());

    let total_timing = total_start.elapsed();
    info!(
        "Emitting txns ran for {} secs(from {} to {}), stopping job...",
        duration.as_secs(),
        total_timing.start_unixtime_s,
        total_timing.end_unixtime_s,
    );
    let stats_by_phase = job.stop_job().await;

    info!("Stopped job");
    info!("Warmup stats: {}", stats_by_phase[0].rate());

    let mut stats: Option<TxnStats> = None;
    let mut stats_by_phase_filtered = Vec::new();
    for i in 0..stats_tracking_phases - 2 {
        let next_i = i + 1;
        let cur = &stats_by_phase[next_i];
        info!("Test stats [test phase {}]: {}", i, cur.rate());
        stats = if let Some(previous) = stats {
            Some(&previous + cur)
        } else {
            Some(cur.clone())
        };
        let latency_breakdown = fetch_latency_breakdown(
            swarm.clone(),
            phase_timing[i].start_unixtime_s,
            phase_timing[i].end_unixtime_s,
        )
        .await?;
        info!(
            "Latency breakdown details for phase {}: from {} to {}: {:?}",
            i, phase_timing[i].start_unixtime_s, phase_timing[i].end_unixtime_s, latency_breakdown
        );
        stats_by_phase_filtered.push(LoadTestPhaseStats {
            emitter_stats: cur.clone(),
            actual_duration: phase_timing[i].duration,
            phase_start_unixtime_s: phase_timing[i].start_unixtime_s,
            phase_end_unixtime_s: phase_timing[i].end_unixtime_s,
            ledger_transactions: NetworkState::ledger_transactions(
                &phase_start_network_state[i],
                &phase_start_network_state[next_i],
            ),
            latency_breakdown,
        });
    }
    info!("Cooldown stats: {}", stats_by_phase.last().unwrap().rate());

    Ok(stats_by_phase_filtered)
}

impl dyn NetworkLoadTest + '_ {
    pub async fn network_load_test<'a>(
        &self,
        ctx: &mut NetworkContext<'a>,
        emit_job_request: EmitJobRequest,
        duration: Duration,
        warmup_duration_fraction: f32,
        cooldown_duration_fraction: f32,
        synchronized_with_job: Option<&mut EmitJob>,
    ) -> Result<Vec<LoadTestPhaseStats>> {
        let destination = self.setup(ctx).await.context("setup NetworkLoadTest")?;
        let clients_to_send_load_to = destination.get_destination_clients(ctx.swarm.clone()).await;

        create_buffered_load(
            ctx.swarm.clone(),
            clients_to_send_load_to,
            emit_job_request,
            duration,
            warmup_duration_fraction,
            cooldown_duration_fraction,
            Some((self, ctx.report)),
            synchronized_with_job,
        )
        .await
    }
}

struct PhaseTimingStart {
    now: Instant,
    unixtime_s: u64,
}

impl PhaseTimingStart {
    fn now() -> PhaseTimingStart {
        let now = Instant::now();
        let unixtime_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("Time went backwards")
            .as_secs();
        PhaseTimingStart { now, unixtime_s }
    }

    fn elapsed(&self) -> PhaseTiming {
        PhaseTiming {
            duration: self.now.elapsed(),
            start_unixtime_s: self.unixtime_s,
            end_unixtime_s: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("Time went backwards")
                .as_secs(),
        }
    }
}

struct PhaseTiming {
    duration: Duration,
    start_unixtime_s: u64,
    end_unixtime_s: u64,
}

pub(crate) struct NetworkState {
    max_version_and_height: Option<(u64, u64)>,
}

impl NetworkState {
    pub async fn new(clients: &[RestClient]) -> NetworkState {
        let max_version_and_height =
            join_all(clients.iter().map(|client| client.get_ledger_information()))
                .await
                .into_iter()
                .filter(|r| r.is_ok())
                .map(|r| r.unwrap().into_inner())
                .map(|s| (s.version, s.block_height))
                .max();
        NetworkState {
            max_version_and_height,
        }
    }

    pub fn ledger_transactions(start: &NetworkState, end: &NetworkState) -> u64 {
        if let (Some((end_version, end_height)), Some((start_version, start_height))) =
            (end.max_version_and_height, start.max_version_and_height)
        {
            (end_version - end_height * 2) - (start_version - start_height * 2)
        } else {
            0
        }
    }
}

pub struct LoadTestPhaseStats {
    pub emitter_stats: TxnStats,
    pub actual_duration: Duration,
    pub phase_start_unixtime_s: u64,
    pub phase_end_unixtime_s: u64,
    pub ledger_transactions: u64,
    pub latency_breakdown: LatencyBreakdown,
}

pub struct CompositeNetworkTest {
    // Wrapper tests - their setup and finish methods are called, before the test ones.
    // TODO don't know how to make this array, and have forge/main.rs work
    pub wrappers: Vec<Box<dyn NetworkLoadTest>>,
    // This is the main test, return values from this test are used in setup, and
    // only it's test function is called.
    pub test: Box<dyn NetworkTest>,
}

impl CompositeNetworkTest {
    pub fn new<W: NetworkLoadTest + 'static, T: NetworkTest + 'static>(
        wrapper: W,
        test: T,
    ) -> CompositeNetworkTest {
        CompositeNetworkTest {
            wrappers: vec![Box::new(wrapper)],
            test: Box::new(test),
        }
    }

    pub fn new_with_two_wrappers<
        T1: NetworkLoadTest + 'static,
        T2: NetworkLoadTest + 'static,
        W: NetworkTest + 'static,
    >(
        wrapper1: T1,
        wrapper2: T2,
        test: W,
    ) -> CompositeNetworkTest {
        CompositeNetworkTest {
            wrappers: vec![Box::new(wrapper1), Box::new(wrapper2)],
            test: Box::new(test),
        }
    }
}

#[async_trait]
impl NetworkTest for CompositeNetworkTest {
    async fn run<'a>(&self, ctxa: NetworkContextSynchronizer<'a>) -> Result<()> {
        {
            let mut ctx_locker = ctxa.ctx.lock().await;
            let ctx = ctx_locker.deref_mut();
            for wrapper in &self.wrappers {
                wrapper.setup(ctx).await?;
            }
        }
        self.test.run(ctxa.clone()).await?;
        {
            let mut ctx_locker = ctxa.ctx.lock().await;
            let ctx = ctx_locker.deref_mut();
            for wrapper in &self.wrappers {
                wrapper.finish(ctx).await?;
            }
        }
        Ok(())
    }
}

impl Test for CompositeNetworkTest {
    fn name(&self) -> &'static str {
        "CompositeNetworkTest"
    }

    fn reporting_name(&self) -> Cow<'static, str> {
        let mut name_builder = self.test.name().to_owned();
        for wrapper in self.wrappers.iter() {
            name_builder = format!("{}({})", wrapper.name(), name_builder);
        }
        name_builder = format!("CompositeNetworkTest({}) with ", name_builder);
        Cow::Owned(name_builder)
    }
}

pub(crate) fn generate_onchain_config_blob(data: &[u8]) -> String {
    let mut buf = String::new();

    write!(buf, "vector[").unwrap();
    for (i, b) in data.iter().enumerate() {
        if i % 20 == 0 {
            if i > 0 {
                writeln!(buf).unwrap();
            }
        } else {
            write!(buf, " ").unwrap();
        }
        write!(buf, "{}u8,", b).unwrap();
    }
    write!(buf, "]").unwrap();
    buf
}

#[cfg(test)]
mod tests {
    use super::skewed_clients;

    fn top_share(list: &[usize], num_top: usize) -> f64 {
        list.iter().filter(|index| **index < num_top).count() as f64 / list.len() as f64
    }

    #[test]
    fn skewed_clients_keep_shares_in_every_prefix() {
        let clients: Vec<usize> = (0..50).collect();
        let list = skewed_clients(clients, 2, 73);
        // 73 * 48 / (27 * 2) rounds to 65, so 2 * 65 + 48 = 178 entries.
        assert_eq!(list.len(), 178);
        assert!((top_share(&list, 2) - 0.73).abs() < 0.01);
        // Every other validator gets at least one entry.
        for index in 0..50 {
            assert!(list.contains(&index));
        }
        // 1,300 emitter workers (200 TPS) cover the list about 7.3 times.
        let workers: Vec<usize> = (0..1300).map(|i| list[i % list.len()]).collect();
        assert!((top_share(&workers, 2) - 0.73).abs() < 0.01);
        // A prefix shorter than the list keeps the shares too.
        assert!((top_share(&list[..60], 2) - 0.73).abs() < 0.05);
    }

    #[test]
    fn skewed_clients_edge_cases() {
        let clients: Vec<usize> = (0..5).collect();
        assert_eq!(skewed_clients(clients.clone(), 0, 73), clients);
        assert_eq!(skewed_clients(clients.clone(), 5, 73), clients);
        assert_eq!(skewed_clients(clients.clone(), 2, 0), clients);
        assert_eq!(skewed_clients(clients.clone(), 2, 100), vec![0, 1]);
        // A small share still gives each top client one entry.
        assert_eq!(skewed_clients(clients, 2, 1).len(), 5);
    }
}
