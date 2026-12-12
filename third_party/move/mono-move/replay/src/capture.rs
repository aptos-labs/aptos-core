// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Captures transactions from chain into a corpus. For each version: fetch the transaction and a
//! chain-backed state view, run it on V1 to record the read-set, then close the module dependency
//! graph so V2 has every module it needs (not just the ones V1's path loads). The on-chain status
//! and auxiliary info come from the committed transactions, fetched in pages.

use crate::{
    completion::{self, Completion},
    corpus::{CorpusWriter, Manifest, Origin, RecordInput},
    import::{
        fetch_committed, retrying_async, Cache, CommittedTxn, Frameworks, RestChainSource,
        FRAMEWORK_ADDRESSES,
    },
    isolated::{self, V2Limits},
    overrides::OverrideConfig,
    range_state::{RangeState, ShardState},
    txn::{is_replayed, txn_kind},
    v1::{self, hit_metering_limit_on_chain},
};
use anyhow::{anyhow, bail, Context, Result};
use aptos_rest_client::AptosBaseUrl;
use aptos_types::{
    state_store::{
        errors::StateViewError,
        state_key::StateKey,
        state_slot::{StateSlot, StateSlotKind},
        state_storage_usage::StateStorageUsage,
        state_value::StateValue,
        StateView, StateViewId, StateViewResult, TStateView,
    },
    transaction::{
        signature_verified_transaction::SignatureVerifiedTransaction, AuxiliaryInfo,
        PersistedAuxiliaryInfo, Transaction, Version,
    },
};
use aptos_validator_interface::{AptosValidatorInterface, RestDebuggerInterface};
use futures::{stream, StreamExt};
use mono_move_replay_common::{
    capture::ReadSetCapturingStateView,
    cli::rest_client,
    modules::{close_module_graph, head_framework_keys},
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    sync::Arc,
};

pub struct CaptureConfig {
    pub base_url: AptosBaseUrl,
    /// An archive node for the shards whose state `base_url`'s node has pruned, if any.
    pub archive_url: Option<AptosBaseUrl>,
    pub api_key: Option<String>,
    pub versions: Vec<Version>,
    pub out: PathBuf,
    pub corpus_id: String,
    pub network: String,
    pub shard_size: usize,
    /// Transactions captured at once.
    pub concurrency: usize,
    /// Whether to complete the state by replaying both VMs.
    pub complete: bool,
    /// The limits each MonoMove replay during completion runs under.
    pub limits: V2Limits,
}

#[derive(Debug, Default, Serialize)]
pub struct CaptureReport {
    pub captured: usize,
    /// Versions left out, by reason.
    pub skipped: BTreeMap<String, usize>,
    /// Keys the replays read beyond the capture run, added as values and as absences.
    pub completed_values: usize,
    pub completed_absent: usize,
    /// Records whose MonoMove replay crashed during completion (see [`crate::isolated`]): kept,
    /// with V1's reads completed (and the first crashed run's, at best), so the comparison reports
    /// the crash. A crash at the time limit
    /// is wall-clock: one that only a loaded host caused may finish in the comparison, and read keys
    /// the record lacks (`incomplete`).
    pub v2_crashes: usize,
    /// Shards read from the archive node, because the network's node had pruned their state.
    pub archive_shards: usize,
    /// Each version left out and why (the reasons counted in `skipped`), in the order skipped.
    /// Not printed with the report: `--skipped-out` writes it.
    #[serde(skip)]
    pub skipped_versions: Vec<SkippedVersion>,
}

/// A version capture left out, and the reason, as counted in [`CaptureReport::skipped`].
#[derive(Debug, Serialize)]
pub struct SkippedVersion {
    pub version: Version,
    pub reason: String,
}

/// How far past a fullnode's oldest version a shard must start to be read from it rather than the
/// archive node: a public fullnode prunes about 15M versions a day, so this leaves hours for the
/// shard's reads before its state is pruned.
const PRUNE_MARGIN: Version = 5_000_000;

/// A node to capture from: its committed transactions and frameworks (`chain`), and state reads
/// (`interface`).
struct Endpoint {
    chain: RestChainSource,
    interface: Arc<RestDebuggerInterface>,
}

impl Endpoint {
    fn new(base_url: AptosBaseUrl, api_key: Option<String>, concurrency: usize) -> Result<Self> {
        let client = rest_client(base_url, api_key)?;
        Ok(Self {
            chain: RestChainSource::from_client(client.clone(), concurrency)?.with_write_sets(),
            interface: Arc::new(RestDebuggerInterface::new(client)),
        })
    }
}

/// The endpoint to read the shard starting at `first` from: the network's node while it still holds
/// the shard's state (with [`PRUNE_MARGIN`] to spare), the archive node otherwise. Archive nodes
/// rate-limit harder, so they read only what the network's node no longer has.
fn endpoint_for<'a>(
    node: &'a Endpoint,
    archive: Option<&'a Endpoint>,
    first: Version,
) -> Result<(&'a Endpoint, bool)> {
    let Some(archive) = archive else {
        return Ok((node, false));
    };
    if needs_archive(first, node.chain.oldest_version()?) {
        Ok((archive, true))
    } else {
        Ok((node, false))
    }
}

/// Whether a shard starting at `first` must be read from the archive node, when the network's node
/// holds state from version `oldest` on: unless its state (after `first - 1`) is at least
/// [`PRUNE_MARGIN`] past `oldest`.
fn needs_archive(first: Version, oldest: Version) -> bool {
    first.saturating_sub(1) < oldest.saturating_add(PRUNE_MARGIN)
}

/// Captures `config.versions` into a new corpus.
pub fn run(config: CaptureConfig) -> Result<(Manifest, CaptureReport)> {
    aptos_logger::Logger::new().init();
    let mut report = CaptureReport::default();
    let mut skip = |version: Version, reason: String| {
        *report.skipped.entry(reason.clone()).or_default() += 1;
        report
            .skipped_versions
            .push(SkippedVersion { version, reason });
    };

    let mut versions = config.versions.clone();
    versions.sort_unstable();
    versions.dedup();
    let node = Endpoint::new(config.base_url, config.api_key.clone(), config.concurrency)?;
    let archive = config
        .archive_url
        .map(|url| Endpoint::new(url, config.api_key, config.concurrency))
        .transpose()?;
    // Records read from an archive of another chain would be silently wrong.
    if let Some(archive) = &archive {
        let (node_chain, archive_chain) = (node.chain.chain_id()?, archive.chain.chain_id()?);
        anyhow::ensure!(
            node_chain == archive_chain,
            "the archive node serves chain {archive_chain}, the network's node chain {node_chain}"
        );
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build tokio runtime")?;
    let mut writer = CorpusWriter::create(
        &config.out,
        &config.corpus_id,
        &config.network,
        Origin::Capture,
        config.shard_size,
    )?;
    // Each release is fetched and added as a framework set once, rather than module by module for
    // every version.
    let mut frameworks = Frameworks::default();
    // State shared by the transactions of contiguous shards, so each key is read from the node
    // about once per run rather than once per transaction.
    let mut range_state = RangeState::default();
    let complete = config.complete;
    let limits = config.limits;
    // A shard at a time, so that memory holds one shard's transactions however long the run.
    for chunk in versions.chunks(config.shard_size.max(1)) {
        let (endpoint, from_archive) = or_stop!(
            writer,
            endpoint_for(&node, archive.as_ref(), chunk[0]),
            "choosing the node to read from"
        );
        if from_archive {
            report.archive_shards += 1;
        }
        let chain = &endpoint.chain;
        let interface = &endpoint.interface;
        let mut committed = or_stop!(
            writer,
            fetch_committed(chain, &Cache::none(), chunk),
            "fetching the committed transactions"
        );
        let shard_state = range_state.begin_shard(chunk, &committed);
        // The shard's framework releases, resolved together: a shard rarely spans an upgrade, so
        // this usually reads the registries twice; each release is fetched once per run.
        let state_versions: Vec<Version> = chunk
            .iter()
            .filter_map(|version| committed.get(version))
            .filter_map(|committed| capture_state_version(committed).ok())
            .collect();
        let releases = frameworks.releases(chain, &Cache::none(), &state_versions);
        let mut releases: HashMap<Version, _> = state_versions.into_iter().zip(releases).collect();
        let mut jobs = vec![];
        for version in chunk {
            let Some(committed) = committed.remove(version) else {
                skip(*version, "not on chain".to_string());
                continue;
            };
            let state_version = match capture_state_version(&committed) {
                Ok(state_version) => state_version,
                Err(reason) => {
                    skip(*version, reason);
                    continue;
                },
            };
            let (release, modules) = match releases.remove(&state_version) {
                Some(Ok(Some(found))) => found,
                Some(Ok(None)) | None => {
                    skip(*version, "no 0x1 package registry".to_string());
                    continue;
                },
                // A version whose release cannot be looked up (its state pruned, say) is skipped
                // like any other that cannot be captured.
                Some(Err(err)) => {
                    eprintln!("version {}: skip: {:#}", version, err);
                    skip(*version, "framework release lookup failed".to_string());
                    continue;
                },
            };
            jobs.push((committed, release, modules));
        }
        // Capturing performs blocking state reads through the REST-backed state view, so each
        // runs off the async worker threads.
        let mut captured: Vec<_> = runtime.block_on(
            stream::iter(jobs)
                .map(|(committed, release, modules)| {
                    let state_view = ChainStateView {
                        interface: interface.clone(),
                        runtime: runtime.handle().clone(),
                        version: committed.version,
                        shard: shard_state.clone(),
                    };
                    async move {
                        let txn = committed.txn.clone();
                        let aux_info = committed.aux_info;
                        let seed = modules.clone();
                        let read_set = tokio::task::spawn_blocking(move || {
                            capture_read_set(txn, aux_info, state_view, &seed, complete, &limits)
                        })
                        .await
                        .map_err(|e| anyhow!("capture task panicked: {e}"))
                        .and_then(|r| r);
                        (committed, release, modules, read_set)
                    }
                })
                .buffer_unordered(config.concurrency.max(1))
                .collect(),
        );
        captured.sort_by_key(|(committed, ..)| committed.version);
        // Every read of the shard is done: release it, so the next shard can roll its base forward.
        drop(shard_state);
        for (committed, release, modules, read_set) in captured {
            let (mut state, absent, completion) = match read_set {
                Ok(captured) => captured,
                // A broken harness would fail every record alike, so it stops the capture.
                Err(err) if isolated::is_harness_error(&err) => {
                    return Err(writer
                        .finish_after(err, &format!("capturing version {}", committed.version)));
                },
                Err(err) => {
                    eprintln!("version {}: skip: {err:#}", committed.version);
                    skip(
                        committed.version,
                        v1::MeteringStop::skip_reason(&err, "capture failed").to_string(),
                    );
                    continue;
                },
            };
            // The capture was seeded with the release, so its framework modules are the release's,
            // which the record refers to as a set. A framework module read from chain besides them
            // would be lost, so such a record is skipped.
            if state
                .keys()
                .any(|key| key.is_aptos_code() && !modules.contains_key(key))
            {
                eprintln!(
                    "version {}: skip: read a framework module its release lacks",
                    committed.version
                );
                skip(
                    committed.version,
                    "framework module outside its release".to_string(),
                );
                continue;
            }
            state.retain(|key, _| !key.is_aptos_code());
            report.completed_values += completion.values;
            report.completed_absent += completion.absent;
            report.v2_crashes += usize::from(completion.v2_crashed);
            let version = committed.version;
            let framework = or_stop!(
                writer,
                frameworks.add(&mut writer, release, &modules),
                format!("capturing version {}", version)
            );
            or_stop!(
                writer,
                writer.add(RecordInput {
                    version,
                    txn: committed.txn,
                    aux_info: committed.aux_info,
                    state,
                    framework: Some(framework),
                    absent,
                    onchain: Some(committed.onchain),
                }),
                format!("capturing version {}", version)
            );
            report.captured += 1;
        }
        eprintln!("captured up to version {:?}", chunk.last());
    }
    let manifest = writer.finish()?;
    Ok((manifest, report))
}

/// The state version `committed` is captured at, or why it is not captured: a kind that is not
/// replayed; a stop at a metering limit on chain (replayed gas-free, a loop that gas bounded could
/// run for ever, and it would not be comparable anyway); or genesis.
fn capture_state_version(committed: &CommittedTxn) -> std::result::Result<Version, String> {
    if !is_replayed(&committed.txn) {
        return Err(format!("{} not replayed", txn_kind(&committed.txn)));
    }
    if hit_metering_limit_on_chain(&committed.onchain.status) {
        return Err("hit a metering limit on chain".to_string());
    }
    committed
        .version
        .checked_sub(1)
        .ok_or_else(|| "genesis".to_string())
}

/// Every value the transaction reads on V1 plus the closure of the modules among them, and the
/// keys it read and found absent. A key a replay reads that is in neither was never observed, and
/// the comparison reports the record as incomplete rather than trusting a guess.
fn capture_read_set(
    txn: Transaction,
    aux_info: PersistedAuxiliaryInfo,
    state_view: impl StateView + Sync,
    framework: &BTreeMap<StateKey, StateValue>,
    complete: bool,
    limits: &V2Limits,
) -> Result<(
    BTreeMap<StateKey, StateValue>,
    BTreeSet<StateKey>,
    Completion,
)> {
    // Run on the same V1 path a replay takes, so the capture records exactly the reads a replay
    // performs, including the environment's on-chain config reads (features, gas schedule).
    let capturing = capturing_view(&state_view, framework);
    let verified = SignatureVerifiedTransaction::Valid(txn.clone());
    let run = v1::execute(&capturing, &verified, &AuxiliaryInfo::new(aux_info, None))?;
    // As for a stop on chain: a metering limit its status on chain does not show (see `V1Run`).
    if run.hit_metering_limit {
        return Err(v1::MeteringStop.into());
    }
    let (read_set, mut absent) = capturing.into_captured()?;
    let mut read_set: BTreeMap<_, _> = read_set.into_iter().collect();

    let fetch = |key: &StateKey| {
        state_view
            .get_state_value(key)
            .map_err(|e| anyhow!("{:?}", e))
    };
    // Close the module dependency graph so V2 (which needs the static closure) has every module.
    // The framework was seeded whole, with its closure: only the other modules are walked.
    let closure = close_module_graph(
        &mut read_set,
        |id| FRAMEWORK_ADDRESSES.contains(id.address()),
        fetch,
    )?;
    // A published module's dependencies are on chain, so a missing one means the fetch failed.
    if !closure.missing.is_empty() {
        bail!("incomplete module closure, missing {:?}", closure.missing);
    }

    if !complete {
        return Ok((read_set, absent, Completion::default()));
    }
    // Add what the patched replay of either VM reads beyond V1's capture run.
    let completion = completion::complete(
        &txn,
        aux_info,
        framework,
        &mut read_set,
        &mut absent,
        &OverrideConfig::for_origin(&Origin::Capture),
        limits,
        fetch,
    )?;
    if completion.incomplete {
        bail!("state still incomplete after completing it");
    }
    Ok((read_set, absent, completion))
}

/// A capturing view preloaded with `framework`, every module at the framework accounts at this
/// version, so the prologue never misses a framework module.
fn capturing_view<'s, S: StateView>(
    state_view: &'s S,
    framework: &BTreeMap<StateKey, StateValue>,
) -> ReadSetCapturingStateView<'s, S> {
    let preloaded = framework
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    // `framework` lists every module at the framework accounts, so a head module there that it
    // lacks is absent on chain. Head modules at other accounts (`aptos-trading`,
    // `aptos-experimental`) are left to be read from chain.
    let absent = head_framework_keys()
        .iter()
        .filter(|key| key.is_aptos_code() && !framework.contains_key(*key))
        .cloned()
        .collect();
    ReadSetCapturingStateView::new(state_view, preloaded, absent, vec![])
}

/// The chain state a transaction at `version` ran on (the state after `version - 1`), read over
/// REST. Each read is retried like every other read from the node: a rate limit or a node behind
/// costs a wait rather than the transaction, while a request the node rejects for good (a pruned
/// version) fails at once. Reads block on `runtime`, so the view is used off its worker threads.
/// In a contiguous shard, reads come from the shard's state (`shard`), which reads each key from
/// the node once and applies the shard's write sets: the same values, with far fewer requests.
struct ChainStateView {
    interface: Arc<RestDebuggerInterface>,
    runtime: tokio::runtime::Handle,
    version: Version,
    shard: Option<Arc<ShardState>>,
}

impl ChainStateView {
    /// The value of `state_key` after `version`, read from the node.
    fn fetch(&self, state_key: &StateKey, version: Version) -> Result<Option<StateValue>> {
        self.runtime.block_on(retrying_async(|| {
            self.interface
                .get_state_value_by_version(state_key, version)
        }))
    }
}

impl TStateView for ChainStateView {
    type Key = StateKey;

    fn id(&self) -> StateViewId {
        StateViewId::Replay
    }

    fn get_state_slot(&self, state_key: &StateKey) -> StateViewResult<StateSlot> {
        let version = self
            .version
            .checked_sub(1)
            .ok_or_else(|| StateViewError::Other("genesis has no state before it".to_string()))?;
        let value = match &self.shard {
            Some(shard) if shard.covers(self.version) => {
                shard.read(state_key, self.version, |key, at| self.fetch(key, at))?
            },
            _ => self.fetch(state_key, version)?,
        };
        Ok(match value {
            Some(value) => StateSlot::new(state_key.clone(), StateSlotKind::ColdOccupied {
                value_version: version,
                value,
            }),
            None => StateSlot::new(state_key.clone(), StateSlotKind::ColdVacant),
        })
    }

    fn get_usage(&self) -> StateViewResult<StateStorageUsage> {
        Ok(StateStorageUsage::new_untracked())
    }

    /// The version the view's state is the input of: the transaction's.
    fn next_version(&self) -> Version {
        self.version
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shards_near_or_past_the_pruning_horizon_read_from_the_archive() {
        let oldest = 100_000_000;
        // Well inside what the node holds.
        assert!(!needs_archive(oldest + PRUNE_MARGIN + 1, oldest));
        // Within the margin: pruning could reach the shard while it is read.
        assert!(needs_archive(oldest + PRUNE_MARGIN, oldest));
        assert!(needs_archive(oldest + 1, oldest));
        // Already pruned.
        assert!(needs_archive(oldest - 1, oldest));
        // A node that prunes nothing serves everything past the margin.
        assert!(!needs_archive(PRUNE_MARGIN + 1, 0));
    }
}
