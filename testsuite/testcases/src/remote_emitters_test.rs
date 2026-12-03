// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Load from many emitter pods, for transactions that one Forge runner cannot sign fast
//! enough (for example SLH-DSA, where one signature takes tens of milliseconds).

use crate::{two_traffics_test::TwoTrafficsTest, LoadDestination, NetworkLoadTest};
use anyhow::{bail, Context};
use aptos_crypto::{ed25519::Ed25519PrivateKey, PrivateKey, Uniform, ValidCryptoMaterialStringExt};
use aptos_forge::{
    create_remote_emitter_pods, delete_remote_emitter_pods, remote_emitter_pod_phases,
    tools_image_for_validators, NetworkContext, NetworkContextSynchronizer, NetworkTest,
    RemoteEmitterPod, Result, Swarm, SwarmExt, Test, TestReport,
};
use aptos_sdk::types::{transaction::authenticator::AuthenticationKey, LocalAccount};
use async_trait::async_trait;
use log::info;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// How long to wait for all emitter pods to run. Pods that still wait for a node after
/// this time are reported, and the test runs with the others.
const POD_START_TIMEOUT: Duration = Duration::from_secs(600);

/// Coins for each emitter account: 10 APT, enough for thousands of transactions plus the
/// maximum gas of one transaction.
const COINS_PER_ACCOUNT: u64 = 1_000_000_000;

/// Maximum gas units of one emitter transaction.
const MAX_GAS_PER_TXN: u64 = 100_000;

/// Transactions that one account sends in each cycle of a constant-rate pod. This is the
/// default of the emitter.
const CONST_TPS_TRANSACTIONS_PER_ACCOUNT: usize = 10;

pub struct RemoteEmittersTest {
    /// Number of emitter pods.
    pub num_pods: usize,
    /// CPU cores per pod. Each pod runs on its own node.
    pub cpu_per_pod: u32,
    pub memory_gib_per_pod: u32,
    /// The `--account-type` of `aptos-transaction-emitter`, for example `slh-dsa`.
    pub account_type: &'static str,
    /// The `--mempool-backlog` of each pod. Not used with `target_tps_per_pod`.
    pub mempool_backlog_per_pod: usize,
    /// The `--target-tps` of each pod. With it, a pod emits at this constant rate and not
    /// at the maximum load.
    pub target_tps_per_pod: Option<usize>,
    /// Coins minted to the source account of each pod.
    pub coins_per_pod: u64,
    /// Time after the pods run and before the measurement starts, so that the pods create
    /// and fund their accounts first.
    pub warmup: Duration,
    /// Traffic from the Forge runner itself, which also measures latency.
    pub inner: TwoTrafficsTest,
    state: Mutex<Option<PodState>>,
}

struct PodState {
    namespace: String,
    names: Vec<String>,
}

impl RemoteEmittersTest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        num_pods: usize,
        cpu_per_pod: u32,
        memory_gib_per_pod: u32,
        account_type: &'static str,
        mempool_backlog_per_pod: usize,
        coins_per_pod: u64,
        warmup: Duration,
        inner: TwoTrafficsTest,
    ) -> Self {
        Self {
            num_pods,
            cpu_per_pod,
            memory_gib_per_pod,
            account_type,
            mempool_backlog_per_pod,
            target_tps_per_pod: None,
            coins_per_pod,
            warmup,
            inner,
            state: Mutex::new(None),
        }
    }

    /// Makes each pod emit at a constant rate.
    pub fn with_target_tps_per_pod(mut self, target_tps_per_pod: usize) -> Self {
        self.target_tps_per_pod = Some(target_tps_per_pod);
        self
    }

    /// The `aptos-transaction-emitter` arguments that set the load of one pod.
    fn load_args(&self) -> Vec<String> {
        match self.target_tps_per_pod {
            Some(target_tps) => vec![
                "--target-tps".to_string(),
                target_tps.to_string(),
                // The CLI derives the number of accounts from the rate.
                "--max-transactions-per-account".to_string(),
                CONST_TPS_TRANSACTIONS_PER_ACCOUNT.to_string(),
            ],
            None => vec![
                "--mempool-backlog".to_string(),
                self.mempool_backlog_per_pod.to_string(),
                // One account per backlog slot keeps every account busy.
                "--num-accounts".to_string(),
                self.mempool_backlog_per_pod.to_string(),
            ],
        }
    }

    fn pod_state(&self) -> Option<(String, Vec<String>)> {
        self.state
            .lock()
            .expect("lock poisoned")
            .as_ref()
            .map(|state| (state.namespace.clone(), state.names.clone()))
    }
}

impl Test for RemoteEmittersTest {
    fn name(&self) -> &'static str {
        "remote emitters test"
    }
}

/// Returns the validator REST endpoints without the `/v1` path, and the Kubernetes
/// namespace, which is the second label of the service host
/// (`<service>.<namespace>.svc`).
fn validator_targets(swarm: &dyn Swarm) -> Result<(Vec<String>, String)> {
    let mut targets = Vec::new();
    let mut namespace = None;
    for validator in swarm.validators() {
        let url = validator.rest_api_endpoint();
        let host = url.host_str().context("validator URL has no host")?;
        let port = url.port_or_known_default().unwrap_or(8080);
        if namespace.is_none() {
            namespace = host.split('.').nth(1).map(str::to_string);
        }
        targets.push(format!("{}://{}:{}", url.scheme(), host, port));
    }
    match namespace {
        Some(namespace) => Ok((targets, namespace)),
        None => bail!(
            "cannot find the namespace in the validator URLs: {:?}",
            targets
        ),
    }
}

#[async_trait]
impl NetworkLoadTest for RemoteEmittersTest {
    async fn setup<'a>(&self, ctx: &mut NetworkContext<'a>) -> Result<LoadDestination> {
        let (targets, namespace) = validator_targets(ctx.swarm.read().await.as_ref())?;
        let image = tools_image_for_validators(&namespace).await?;
        info!(
            "Starting {} emitter pods with image {} for {} validators in {}",
            self.num_pods,
            image,
            targets.len(),
            namespace
        );

        // One funded source account per pod, so pods do not share a sequence number.
        let mut public_info = ctx.swarm.read().await.aptos_public_info();
        let mut pods = Vec::with_capacity(self.num_pods);
        // The pods emit until the test deletes them.
        let emit_duration = ctx.global_duration + self.warmup + Duration::from_secs(1800);
        for index in 0..self.num_pods {
            let key = Ed25519PrivateKey::generate(&mut rand::rngs::OsRng);
            let address = AuthenticationKey::ed25519(&key.public_key()).account_address();
            public_info
                .create_user_account(&key.public_key())
                .await
                .with_context(|| format!("create source account {}", index))?;
            public_info
                .mint(address, self.coins_per_pod)
                .await
                .with_context(|| format!("fund source account {}", index))?;
            let source = LocalAccount::new(address, key, 0);

            let mut args = vec!["--targets".to_string()];
            args.extend(targets.iter().cloned());
            args.extend([
                "--coin-source-key".to_string(),
                source
                    .private_key()
                    .to_encoded_string()
                    .context("encode source key")?,
                "--account-type".to_string(),
                self.account_type.to_string(),
            ]);
            // The CLI needs either the number of accounts or the transactions per account.
            args.extend(self.load_args());
            args.extend([
                // By default the CLI budgets the maximum gas for every transaction of the
                // whole run, which needs far more coins than the source has.
                "--coins-per-account-override".to_string(),
                COINS_PER_ACCOUNT.to_string(),
                // The default maximum gas (20 million units) needs more balance than
                // COINS_PER_ACCOUNT. A transfer uses a few thousand units.
                "--max-gas-per-txn".to_string(),
                MAX_GAS_PER_TXN.to_string(),
                "--duration".to_string(),
                emit_duration.as_secs().to_string(),
                // Signing a batch can take seconds, so give transactions more time.
                "--txn-expiration-time-secs".to_string(),
                "120".to_string(),
            ]);
            pods.push(RemoteEmitterPod {
                name: format!("forge-emitter-{}", index),
                args,
            });
        }

        create_remote_emitter_pods(
            &namespace,
            &image,
            self.cpu_per_pod,
            self.memory_gib_per_pod,
            &pods,
        )
        .await?;
        let names: Vec<String> = pods.into_iter().map(|pod| pod.name).collect();
        *self.state.lock().expect("lock poisoned") = Some(PodState {
            namespace: namespace.clone(),
            names: names.clone(),
        });

        let start = Instant::now();
        loop {
            let phases = remote_emitter_pod_phases(&namespace, &names).await?;
            let running = phases
                .iter()
                .filter(|(_, phase)| phase == "Running")
                .count();
            info!("Emitter pods running: {}/{}", running, names.len());
            if running == names.len() || start.elapsed() > POD_START_TIMEOUT {
                info!("Emitter pod phases: {:?}", phases);
                break;
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
        info!(
            "Waiting {}s for the emitter pods to create their accounts",
            self.warmup.as_secs()
        );
        tokio::time::sleep(self.warmup).await;

        self.inner.setup(ctx).await
    }

    async fn test(
        &self,
        swarm: Arc<tokio::sync::RwLock<Box<dyn Swarm>>>,
        report: &mut TestReport,
        duration: Duration,
    ) -> Result<()> {
        let (start_version, _) = swarm
            .read()
            .await
            .get_client_with_newest_ledger_version()
            .await
            .context("no clients replied for start version")?;
        let start = Instant::now();

        self.inner.test(swarm.clone(), report, duration).await?;

        let (end_version, _) = swarm
            .read()
            .await
            .get_client_with_newest_ledger_version()
            .await
            .context("no clients replied for end version")?;
        let elapsed = start.elapsed().as_secs_f64();
        // Ledger versions also count block metadata and epilogue transactions.
        report.report_text(format!(
            "Chain-wide committed versions per second, all emitters: {:.2} ({} versions in {:.0}s)",
            (end_version - start_version) as f64 / elapsed,
            end_version - start_version,
            elapsed
        ));
        if let Some((namespace, names)) = self.pod_state() {
            let phases = remote_emitter_pod_phases(&namespace, &names).await?;
            let running = phases
                .iter()
                .filter(|(_, phase)| phase == "Running")
                .count();
            report.report_text(format!(
                "Emitter pods running at the end of the test: {}/{} {:?}",
                running,
                names.len(),
                phases
            ));
        }
        Ok(())
    }

    async fn finish<'a>(&self, ctx: &mut NetworkContext<'a>) -> Result<()> {
        if let Some((namespace, names)) = self.pod_state() {
            delete_remote_emitter_pods(&namespace, &names).await?;
        }
        self.inner.finish(ctx).await
    }
}

#[async_trait]
impl NetworkTest for RemoteEmittersTest {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        <dyn NetworkLoadTest>::run(self, ctx).await
    }
}
