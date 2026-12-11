// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

#![allow(clippy::field_reassign_with_default)]

use anyhow::{bail, ensure, format_err, Context, Result};
use aptos_forge::{config::ForgeConfig, Options, *};
use aptos_logger::Level;
use clap::{Parser, Subcommand};
use futures::{future, FutureExt};
use rand::{rngs::ThreadRng, seq::SliceRandom, Rng};
use serde_json::{json, Value};
use std::{
    self, collections::BTreeMap, num::NonZeroUsize, path::PathBuf, process, sync::Arc,
    time::Duration,
};
use sugars::{boxed, hmap};
use suites::{
    dag::get_dag_test,
    indexer::get_indexer_test,
    land_blocking::get_land_blocking_test,
    multi_region::get_multi_region_test,
    pfn::get_pfn_test,
    realistic_environment::get_realistic_env_test,
    state_sync::get_state_sync_test,
    ungrouped::{
        chaos_test_suite, get_ungrouped_test, k8s_test_suite, local_test_suite, pre_release_suite,
        run_forever,
    },
};
use tokio::runtime::Runtime;

mod suites;

#[cfg(unix)]
#[global_allocator]
static ALLOC: jemallocator::Jemalloc = jemallocator::Jemalloc;

#[derive(Parser, Debug)]
struct Args {
    #[clap(long, default_value_t = 300)]
    duration_secs: usize,
    #[clap(flatten)]
    options: Options,
    #[clap(long)]
    num_validators: Option<usize>,
    #[clap(long)]
    num_validator_fullnodes: Option<usize>,
    #[clap(
        long,
        help = "Specify a test suite to run",
        default_value = "land_blocking"
    )]
    suite: String,

    // subcommand groups
    #[clap(subcommand)]
    cli_cmd: CliCommand,
}

#[derive(Subcommand, Debug)]
enum CliCommand {
    /// Subcommands to run forge tests
    #[clap(subcommand)]
    Test(TestCommand),
    /// Subcommands to set up or manage running forge networks
    #[clap(subcommand)]
    Operator(OperatorCommand),
}

#[derive(Subcommand, Debug)]
enum TestCommand {
    /// Run tests using the local swarm backend
    LocalSwarm(LocalSwarm),
    /// Run tests in cluster using the remote kubernetes backend
    K8sSwarm(K8sSwarm),
}

#[derive(Subcommand, Debug)]
enum OperatorCommand {
    /// Set the image tag for a node in the cluster
    SetNodeImageTag(SetNodeImageTag),
    /// Clean up an existing cluster
    CleanUp(CleanUp),
    /// Create a new cluster for testing purposes
    Create(Create),
}

#[derive(Parser, Debug)]
struct LocalSwarm {
    #[clap(long, help = "directory to build local swarm under")]
    swarmdir: Option<String>,
    #[clap(
        long,
        help = "Per-node CPU affinity (colon-separated). E.g. '0-5,7-8:10-20,23' pins node 0 to CPUs 0-5,7-8 and node 1 to CPUs 10-20,23"
    )]
    cpu_affinity: Option<String>,
    #[clap(
        long,
        help = "Per-node NUMA memory binding (colon-separated). E.g. '0:1-2:1,3' binds node 0 to NUMA node 0, node 1 to 1-2, node 2 to 1,3"
    )]
    mem_bind: Option<String>,
    #[clap(
        long,
        help = "Execution concurrency level for each node",
        default_value_t = 1
    )]
    concurrency_level: u16,
    #[clap(
        long,
        help = "Path to a pre-built aptos-node binary (skips cargo build)"
    )]
    aptos_node_binary: Option<String>,
    #[clap(long, help = "Automatically restart crashed validator nodes")]
    auto_restart: bool,
}

#[derive(Parser, Debug)]
struct K8sSwarm {
    #[clap(long, help = "The kubernetes namespace to use for test")]
    namespace: Option<String>,
    #[clap(
        long,
        help = "The image tag currently is used for validators",
        default_value = "devnet"
    )]
    image_tag: String,
    #[clap(
        long,
        help = "For supported tests, the image tag for validators to upgrade to",
        default_value = "devnet"
    )]
    upgrade_image_tag: String,
    #[clap(
        long,
        help = "Path to flattened directory containing compiled Move modules"
    )]
    move_modules_dir: Option<String>,
    #[clap(
        long,
        help = "If set, uses kubectl port-forward instead of assuming k8s DNS access"
    )]
    port_forward: bool,
    #[clap(
        long,
        help = "If set, reuse the forge testnet active in the specified namespace"
    )]
    reuse: bool,
    #[clap(
        long,
        help = "If set, keeps the forge testnet active in the specified namespace"
    )]
    keep: bool,
    #[clap(long, help = "If set, enables HAProxy for each of the validators")]
    enable_haproxy: bool,
    #[clap(
        long,
        help = "Retain debug logs and above for all nodes instead of just the first 5 nodes"
    )]
    retain_debug_logs: bool,
    #[clap(long, help = "If set, spins up an indexer stack alongside the testnet")]
    enable_indexer: bool,
    #[clap(
        long,
        help = "Number of public full nodes (PFNs) to deploy alongside the testnet (0 to disable). Overrides the test suite default if set."
    )]
    num_pfns: Option<usize>,
    #[clap(
        long,
        help = "The deployer profile used to spin up and configure forge infrastructure",
        default_value = &DEFAULT_FORGE_DEPLOYER_PROFILE,
    )]
    deployer_profile: String,
}

#[derive(Parser, Debug)]
struct SetNodeImageTag {
    #[clap(long, help = "The name of the node StatefulSet to update")]
    stateful_set_name: String,
    #[clap(long, help = "The name of the container to update")]
    container_name: String,
    #[clap(long, help = "The docker image tag to use for the node")]
    image_tag: String,
    #[clap(long, help = "The kubernetes namespace to clean up")]
    namespace: String,
}

#[derive(Parser, Debug)]
struct CleanUp {
    #[clap(
        long,
        help = "The kubernetes namespace to clean up. If unset, attemps to cleanup all by using forge-management configmaps"
    )]
    namespace: Option<String>,
    #[clap(long, help = "If set, skips the actual cleanup")]
    dry_run: bool,
}

#[derive(Parser, Debug)]
struct Create {
    #[clap(long, help = "The kubernetes namespace to create in")]
    namespace: String,
    #[clap(long, default_value_t = 30)]
    num_validators: usize,
    #[clap(long, default_value_t = 1)]
    num_fullnodes: usize,
    #[clap(
        long,
        help = "Override the image tag used for validators",
        default_value = "main"
    )]
    validator_image_tag: String,
    #[clap(
        long,
        help = "Override the image tag used for testnet-specific components",
        default_value = "main"
    )]
    testnet_image_tag: String,
    #[clap(
        long,
        help = "Path to flattened directory containing compiled Move modules"
    )]
    move_modules_dir: Option<String>,
    #[clap(
        long,
        help = "If set, dont use kubectl port forward to access the cluster"
    )]
    connect_directly: bool,
    #[clap(long, help = "If set, enables HAProxy for each of the validators")]
    enable_haproxy: bool,
    #[clap(long, help = "If set, spins up an indexer stack alongside the testnet")]
    enable_indexer: bool,
    #[clap(
        long,
        help = "Override the image tag used for indexer",
        requires = "enable_indexer"
    )]
    indexer_image_tag: Option<String>,
    #[clap(
        long,
        help = "Number of public full nodes (PFNs) to deploy alongside the testnet (0 to disable)",
        default_value = "0"
    )]
    num_pfns: usize,
    #[clap(
        long,
        help = "The deployer profile used to spin up and configure forge infrastructure",
        default_value = &DEFAULT_FORGE_DEPLOYER_PROFILE,

    )]
    deployer_profile: String,
}
/// Make an easy to remember random namespace for your testnet
fn random_namespace<R: Rng>(dictionary: Vec<String>, rng: &mut R) -> Result<String> {
    // Pick four random words
    let random_words = dictionary
        .choose_multiple(rng, 4)
        .cloned()
        .collect::<Vec<String>>();
    Ok(format!("forge-{}", random_words.join("-")))
}

fn main() -> Result<()> {
    let mut logger = aptos_logger::Logger::new();
    logger.channel_size(1000).is_async(false).level(Level::Info);
    logger.build();

    env_logger::init();

    let args = Args::parse();
    let duration = Duration::from_secs(args.duration_secs as u64);
    let suite_name: &str = args.suite.as_ref();

    let runtime = Runtime::new()?;
    match args.cli_cmd {
        // cmd input for test
        CliCommand::Test(ref test_cmd) => {
            // Identify the test suite to run
            let (base_suite, slim) = if let Some(name) = suite_name.strip_prefix("bls_slim_") {
                (name, Some(true))
            } else if let Some(name) = suite_name.strip_prefix("bls_control_") {
                (name, Some(false))
            } else {
                (suite_name, None)
            };
            let mut test_suite = get_test_suite(base_suite, duration, test_cmd)?;
            if let Some(slim) = slim {
                test_suite = with_bls_message_comparison(test_suite, slim);
            }

            // Identify the number of validators and fullnodes to run
            // (if overriding what test has specified)
            if let Some(num_validators) = args.num_validators {
                let num_validators_non_zero = NonZeroUsize::new(num_validators)
                    .context("--num-validators must be positive!")?;
                test_suite = test_suite.with_initial_validator_count(num_validators_non_zero);

                // Verify the number of fullnodes is less than the validators
                if let Some(num_validator_fullnodes) = args.num_validator_fullnodes {
                    if num_validator_fullnodes > num_validators {
                        return Err(format_err!(
                            "Cannot have more fullnodes than validators! Fullnodes: {:?}, validators: {:?}.",
                            num_validator_fullnodes, num_validators
                        ));
                    }
                }
            }
            if let Some(num_validator_fullnodes) = args.num_validator_fullnodes {
                test_suite = test_suite.with_initial_fullnode_count(num_validator_fullnodes)
            }

            // Run the test suite
            match test_cmd {
                TestCommand::LocalSwarm(local_cfg) => {
                    // Loosen all criteria for local runs
                    test_suite.get_success_criteria_mut().min_avg_tps = 400.0;
                    let previous_emit_job = test_suite.get_emit_job().clone();
                    let test_suite =
                        test_suite.with_emit_job(previous_emit_job.mode(EmitJobMode::MaxLoad {
                            mempool_backlog: 5000,
                        }));
                    let swarm_dir = local_cfg.swarmdir.clone();
                    let cpu_affinities = local_cfg
                        .cpu_affinity
                        .as_deref()
                        .map(|s| s.split(':').map(String::from).collect())
                        .unwrap_or_default();
                    let mem_binds = local_cfg
                        .mem_bind
                        .as_deref()
                        .map(|s| s.split(':').map(String::from).collect())
                        .unwrap_or_default();
                    let factory = if let Some(ref binary) = local_cfg.aptos_node_binary {
                        LocalFactory::from_binary(PathBuf::from(binary), swarm_dir)?
                    } else {
                        LocalFactory::from_workspace(swarm_dir)?
                    }
                    .with_node_affinities(cpu_affinities, mem_binds)
                    .with_concurrency_level(local_cfg.concurrency_level)
                    .with_auto_restart(local_cfg.auto_restart);
                    let forge = Forge::new(&args.options, test_suite, duration, factory);
                    run_forge(forge, &args.options)
                },
                TestCommand::K8sSwarm(k8s) => {
                    if let Some(num_pfns) = k8s.num_pfns {
                        test_suite = test_suite.with_num_pfns(num_pfns);
                    }
                    if let Some(move_modules_dir) = &k8s.move_modules_dir {
                        test_suite = test_suite.with_genesis_modules_path(move_modules_dir.clone());
                    }
                    let namespace = if k8s.namespace.is_none() {
                        let mut rng: ThreadRng = rand::thread_rng();
                        // Lets pick some four letter words ;)
                        let words = random_word::all_len(4)
                            .ok_or_else(|| {
                                format_err!(
                                    "Failed to get namespace, rerun with --namespace <namespace>"
                                )
                            })?
                            .to_vec()
                            .iter()
                            .map(|s| s.to_string())
                            .collect::<Vec<String>>();
                        random_namespace(words, &mut rng)?
                    } else {
                        k8s.namespace.clone().unwrap()
                    };
                    let forge_runner_mode =
                        ForgeRunnerMode::try_from_env().unwrap_or(ForgeRunnerMode::K8s);
                    let pfn_deployment_configs = test_suite.build_pfn_deployment_configs();
                    let pfn_base_node_config = test_suite.build_pfn_base_node_config();
                    let forge = Forge::new(
                        &args.options,
                        test_suite,
                        duration,
                        K8sFactory::new(
                            namespace,
                            k8s.image_tag.clone(),
                            k8s.upgrade_image_tag.clone(),
                            // We want to port forward if we're running locally because local means we're not in cluster
                            k8s.port_forward || forge_runner_mode == ForgeRunnerMode::Local,
                            k8s.reuse,
                            k8s.keep,
                            k8s.enable_haproxy,
                            k8s.enable_indexer,
                            pfn_deployment_configs,
                            pfn_base_node_config,
                            k8s.deployer_profile.clone(),
                        )?,
                    );
                    run_forge(forge, &args.options)
                },
            }
        },
        // cmd input for cluster operations
        CliCommand::Operator(op_cmd) => match op_cmd {
            OperatorCommand::SetNodeImageTag(set_stateful_set_image_tag_config) => {
                runtime.block_on(set_stateful_set_image_tag(
                    set_stateful_set_image_tag_config.stateful_set_name,
                    set_stateful_set_image_tag_config.container_name,
                    set_stateful_set_image_tag_config.image_tag,
                    set_stateful_set_image_tag_config.namespace,
                ))?;
                Ok(())
            },
            OperatorCommand::CleanUp(cleanup) => {
                if let Some(namespace) = cleanup.namespace {
                    runtime.block_on(uninstall_testnet_resources(namespace))?;
                } else {
                    runtime.block_on(cleanup_cluster_with_management(cleanup.dry_run))?;
                }
                Ok(())
            },
            OperatorCommand::Create(create) => {
                let kube_client = runtime.block_on(create_k8s_client())?;
                let era = generate_new_era();
                let indexer_image_tag = create
                    .indexer_image_tag
                    .or(Some(create.validator_image_tag.clone()))
                    .expect("Expected indexer or validator image tag to use");
                let config: Value = serde_json::from_value(json!({
                    "profile": create.deployer_profile,
                    "era": era.clone(),
                    "namespace": create.namespace.clone(),
                    "indexer-grpc-values": {
                        "indexerGrpcImage": format!("{}:{}", INDEXER_GRPC_DOCKER_IMAGE_REPO, &indexer_image_tag),
                        "fullnodeConfig": {
                            "image": format!("{}:{}", VALIDATOR_DOCKER_IMAGE_REPO, &indexer_image_tag),
                        }
                    },
                }))?;

                // Clone values needed by multiple deployer futures before they move
                let pfn_kube_client = kube_client.clone();
                let pfn_namespace = create.namespace.clone();
                let pfn_era = era.clone();
                let pfn_image_tag = create.validator_image_tag.clone();
                let pfn_profile = create.deployer_profile.clone();
                let num_pfns = create.num_pfns;

                let deploy_testnet_fut = async {
                    install_testnet_resources(
                        era.clone(),
                        create.namespace.clone(),
                        create.num_validators,
                        create.num_fullnodes,
                        create.validator_image_tag,
                        create.testnet_image_tag,
                        create.move_modules_dir,
                        false, // since we skip_collecting_running_nodes, we don't connect directly to the nodes to validate their health
                        create.enable_haproxy,
                        create.enable_indexer,
                        create.deployer_profile,
                        None,
                        None,
                        true,
                    )
                    .await
                }
                .boxed();

                let deploy_indexer_fut = async {
                    if create.enable_indexer {
                        let indexer_deployer = ForgeDeployerManager::new(
                            kube_client.clone(),
                            create.namespace.clone(),
                            FORGE_INDEXER_DEPLOYER_DOCKER_IMAGE_REPO.to_string(),
                            None,
                        );
                        indexer_deployer.start(config).await?;
                        indexer_deployer.wait_completed().await
                    } else {
                        Ok(())
                    }
                }
                .boxed();

                let deploy_pfn_fut = async move {
                    if num_pfns > 0 {
                        let genesis_bucket_path = format!(
                            "{}/{}/{}",
                            FORGE_GENESIS_SHARED_BUCKET, pfn_namespace, pfn_era
                        );
                        let pfn_deployment_configs: Vec<Value> = (0..num_pfns)
                            .map(|i| json!({ "helmReleaseName": format!("pfn-{}", i) }))
                            .collect();
                        let pfn_config: Value = serde_json::from_value(json!({
                            "profile": pfn_profile,
                            "era": pfn_era,
                            "namespace": pfn_namespace,
                            "pfn-deployments": pfn_deployment_configs,
                            "pfn-values": {
                                "imageTag": pfn_image_tag,
                                "genesis_bucket_path": genesis_bucket_path,
                                "chain": {
                                    "era": pfn_era,
                                    "name": "ephemeral",
                                },
                            },
                        }))?;
                        let pfn_deployer = ForgeDeployerManager::new(
                            pfn_kube_client,
                            pfn_namespace.clone(),
                            FORGE_PFN_DEPLOYER_DOCKER_IMAGE_REPO.to_string(),
                            None,
                        );
                        pfn_deployer.start(pfn_config).await?;
                        pfn_deployer.wait_completed().await
                    } else {
                        Ok(())
                    }
                }
                .boxed();

                runtime.block_on(future::try_join3(
                    deploy_testnet_fut,
                    deploy_indexer_fut,
                    deploy_pfn_fut,
                ))?;
                Ok(())
            },
        },
    }
}

pub fn run_forge<F: Factory>(forge: Forge<F>, options: &Options) -> Result<()> {
    if options.list {
        forge.list()?;

        return Ok(());
    }

    let forge_result = forge.run();
    let summary = forge_result.map_err(|e| {
        eprintln!("Failed to run tests:\n{}", e);
        anyhow::anyhow!(e)
    })?;

    if summary.success() {
        Ok(())
    } else if summary.is_soft_failure() {
        process::exit(51);
    } else {
        process::exit(1);
    }
}

fn with_bls_message_comparison(mut suite: ForgeConfig, slim: bool) -> ForgeConfig {
    let original_override = suite.validator_override_node_config_fn.take();
    suite
        .with_validator_override_node_config_fn(Arc::new(move |config, base_config| {
            if let Some(override_config) = &original_override {
                override_config(config, base_config);
            }
            config.consensus.slim_vote_msgs = slim;
            config.consensus.slim_opt_proposal_msgs = slim;
            config.consensus.slim_proposal_msgs = slim;
            config.consensus.slim_round_timeout_msgs = slim;
        }))
        .add_network_test(ReportConsensusMessageBytes { slim })
}

struct ReportConsensusMessageBytes {
    slim: bool,
}

impl Test for ReportConsensusMessageBytes {
    fn name(&self) -> &'static str {
        "network::consensus-message-bytes"
    }
}

#[async_trait::async_trait]
impl NetworkTest for ReportConsensusMessageBytes {
    async fn run<'a>(&self, ctx: NetworkContextSynchronizer<'a>) -> Result<()> {
        let swarm = ctx.ctx.lock().await.swarm.clone();
        let query = r#"sum by (type) (aptos_consensus_sent_msg_bytes{role="validator"})"#;
        let result = swarm.read().await.query_metrics(query, None, None).await;
        let sent_bytes: BTreeMap<_, _> = match result {
            Ok(result) => result
                .as_instant()
                .unwrap_or_default()
                .iter()
                .filter_map(|sample| {
                    let message_type = sample.metric().get("type")?;
                    Some((message_type.clone(), sample.sample().value()))
                })
                .collect(),
            Err(error) => {
                ctx.report_text(format!("Consensus byte metrics unavailable: {error}"))
                    .await;
                return Ok(());
            },
        };
        let total_bytes: f64 = sent_bytes.values().sum();
        if total_bytes <= 0.0 {
            ctx.report_text("No consensus message bytes collected".to_owned())
                .await;
            return Ok(());
        }
        let summary = format!(
            "Consensus BCS bytes sent since swarm launch (slim={}): total={total_bytes}, by_type={sent_bytes:?}",
            self.slim
        );
        println!("{summary}");
        ctx.report_text(summary).await;
        let sent_slim_votes = sent_bytes
            .get("SlimVoteMsg")
            .is_some_and(|bytes| *bytes > 0.0);
        ensure!(
            sent_slim_votes == self.slim,
            "SlimVoteMsg bytes disagreed with the configured slim mode"
        );
        Ok(())
    }
}

// TODO: can we clean this function up?
/// Returns the test suite for the given test name
fn get_test_suite(
    test_name: &str,
    duration: Duration,
    test_cmd: &TestCommand,
) -> Result<ForgeConfig> {
    // These are high level suite aliases that express an intent
    let suite_aliases = hmap! {
        "local_test_suite" => boxed!(local_test_suite) as Box<dyn Fn() -> ForgeConfig>,
        "pre_release" => boxed!(pre_release_suite),
        "run_forever" => boxed!(run_forever),
        "k8s_suite" => boxed!(k8s_test_suite),
        "chaos" => boxed!(|| chaos_test_suite(duration)),
    };

    if let Some(test_suite) = suite_aliases.get(test_name) {
        return Ok(test_suite());
    }

    // Otherwise, check the test name against the grouped test suites
    // This is done in order of priority
    // A match higher up in the list will take precedence
    let named_test_suites = [
        boxed!(|| get_land_blocking_test(test_name, duration, test_cmd))
            as Box<dyn Fn() -> Option<ForgeConfig>>,
        boxed!(|| get_multi_region_test(test_name)),
        boxed!(|| get_pfn_test(test_name, duration)),
        boxed!(|| get_realistic_env_test(test_name, duration, test_cmd)),
        boxed!(|| get_state_sync_test(test_name)),
        boxed!(|| get_dag_test(test_name, duration, test_cmd)),
        boxed!(|| get_indexer_test(test_name)),
        boxed!(|| get_ungrouped_test(test_name, duration)),
    ];

    for named_suite in named_test_suites.iter() {
        if let Some(suite) = named_suite() {
            return Ok(suite);
        }
    }

    bail!(format_err!("Invalid --suite given: {:?}", test_name))
}
#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_random_namespace() {
        let mut rng = rand::rngs::mock::StepRng::new(100, 1);
        let words = ["apple", "banana", "carrot", "durian", "eggplant", "fig"]
            .to_vec()
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<String>>();
        let namespace = random_namespace(words, &mut rng).unwrap();
        assert_eq!(namespace, "forge-durian-eggplant-fig-apple");
    }

    #[test]
    fn verify_tool() {
        use clap::CommandFactory;
        Args::command().debug_assert()
    }
}
