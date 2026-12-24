// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Forge-only Simple-IT with one-round proposal lookahead. The validator transport authenticates
//! each peer. Only direct messages contribute to Bracha RBC and notification.
//! Executed LedgerInfos retain Aptos BLS signatures for storage and repair.
mod auth;
mod checkpoint;
#[cfg(all(unix, feature = "failpoints"))]
pub use checkpoint::provision_swarm_epoch;
mod journal;
mod lookahead;
#[cfg(unix)]
pub mod provision;
mod recovery;
mod registry;
mod repair;
pub(crate) use journal::{witness::Witness, Journal};
pub(crate) use registry::Registry;
mod round;
mod rules;
use self::{
    checkpoint::count,
    round::{Round, Signal},
};
use crate::{
    block_storage::{BlockReader, BlockStore},
    liveness::{proposal_generator::ProposalGenerator, proposer_election::ProposerElection},
    network::NetworkSender,
    network_interface::ConsensusMsg,
    persistent_liveness_storage::RootInfo,
};
use anyhow::{ensure, Result};
use aptos_bitvec::BitVec;
use aptos_config::config::{BlockTransactionFilterConfig, ConsensusConfig};
use aptos_consensus_types::{
    block::Block,
    block_data::{BlockData, BlockType},
    common::Author,
    payload_pull_params::{OptQSPayloadPullParams, PerBatchKindTxnLimits},
    proof_of_store::{BatchKind, ProofCache},
    quorum_cert::QuorumCert,
    vote_data::VoteData,
    wrapped_ledger_info::WrappedLedgerInfo,
};
use aptos_crypto::{bls12381, hash::ACCUMULATOR_PLACEHOLDER_HASH, HashValue};
use aptos_logger::prelude::*;
use aptos_types::{
    aggregate_signature::AggregateSignature,
    block_info::BlockInfo,
    epoch_state::EpochState,
    ledger_info::{LedgerInfo, LedgerInfoWithSignatures},
    on_chain_config::{
        OnChainChunkyDKGConfig, OnChainConsensusConfig, OnChainJWKConsensusConfig,
        OnChainRandomnessConfig, ProposerElectionType, ValidatorTxnConfig,
    },
};
use futures::channel::oneshot;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

// ProofManager chooses the V2 wire format only when pull parameters
// are supplied. Exclude all authors from the optimistic (unproven) pass
// while allowing the ordinary proof and inline passes to keep V2 data.
pub(crate) struct ProvenBatches(pub Vec<Author>);
impl crate::liveness::proposal_status_tracker::TOptQSPullParamsProvider for ProvenBatches {
    fn get_params(&self) -> Option<OptQSPayloadPullParams> {
        Some(OptQSPayloadPullParams {
            exclude_authors: self.0.iter().copied().collect(),
            minimum_batch_age_usecs: 0,
            enable_opt_qs_v2_payload: true,
            per_kind_txn_limits: PerBatchKindTxnLimits::new(
                [(BatchKind::Encrypted, 0)].into_iter().collect(),
            ),
        })
    }
}

pub(crate) type Inbox = mpsc::Sender<(Author, Message)>;
const HISTORY: usize = 1536;
const WINDOW: u64 = 32;

pub(crate) fn repair_timer(phase: &'static str) -> aptos_metrics_core::HistogramTimer {
    crate::counters::SIMPLE_IT_REPAIR_SECONDS
        .with_label_values(&[phase])
        .start_timer()
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Message {
    pub(crate) epoch: u64,
    round: u64,
    body: Body,
    signature: Option<aptos_types::ml_dsa::MlDsa65Signature>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
enum Body {
    Proposal(Box<BlockData>),
    Vote(Signal),
    Replay,
    Fetch(HashValue),
    Data(Box<BlockData>),
    Probe(u64),
    Ahead(u64, u64),
    Sync(u64, u64),
    Decision(Box<LedgerInfoWithSignatures>),
    History(
        Vec<BlockData>,
        Box<LedgerInfoWithSignatures>,
        Option<Box<checkpoint::Certificate>>,
    ),
    RequestShare,
    Checkpoint(Box<checkpoint::Share>),
    Direct(
        Vec<journal::Link>,
        Vec<BlockData>,
        Box<LedgerInfoWithSignatures>,
        Box<checkpoint::Certificate>,
    ),
    ReplayRange(u8),
    ReplayVotes(Vec<(u64, Vec<Signal>)>),
}
impl Message {
    fn wire(journal: &Journal, epoch: u64, round: u64, body: Body) -> ConsensusMsg {
        let signature = journal.auth.as_ref().map(|keys| {
            keys.sign(epoch, round, &body)
                .expect("Simple-IT message signing failed")
        });
        if signature.is_some() {
            count("message_signed");
        }
        ConsensusMsg::SimpleIt(Box::new(Self {
            epoch,
            round,
            body,
            signature,
        }))
    }

    pub fn name(&self) -> &'static str {
        match &self.body {
            Body::Proposal(_) => "SimpleITProposal",
            Body::Vote(Signal::Echo(_)) => "SimpleITEcho",
            Body::Vote(Signal::Ready(_)) => "SimpleITReady",
            Body::Vote(Signal::Commit) => "SimpleITCommit",
            Body::Vote(Signal::Timeout) => "SimpleITTimeout",
            Body::Vote(Signal::Accept) => "SimpleITAccept",
            Body::Checkpoint(_) => "SimpleITCheckpoint",
            Body::RequestShare
            | Body::Probe(_)
            | Body::Ahead(..)
            | Body::ReplayRange(_)
            | Body::Replay
            | Body::Fetch(_)
            | Body::Sync(..) => "SimpleITRequest",
            Body::Data(_)
            | Body::Decision(_)
            | Body::History(..)
            | Body::Direct(..)
            | Body::ReplayVotes(_) => "SimpleITRepair",
        }
    }
}

#[derive(Default)]
struct Slot {
    state: Round,
    // At most one ECHO candidate and the digest actually delivered by RBC.
    data: HashMap<HashValue, Block>,
    proposed: bool,
    started: bool,
    prepared_child: bool,
    deferred_echo: Option<HashValue>,
    restored_relays: Vec<Signal>,
}

#[derive(Clone, Copy)]
enum Evidence {
    Leader,
    // Only a digest already delivered by a READY quorum is accepted.
    Delivered(HashValue),
    // Every link must match and the terminal id must match the verified
    // execution certificate before any block enters the store.
    CertifiedPath,
}

struct SyncPlan {
    root: RootInfo,
    window: Vec<Block>,
    path: Vec<Block>,
    compact: u64,
    ticket: rules::Ticket,
}

// A parent descriptor for the existing block format. No signer bits and
// no signature. Never accepted as evidence of agreement, or persisted as a QC.
fn descriptor(b: &Block, n: usize) -> QuorumCert {
    let info = b.gen_block_info(*ACCUMULATOR_PLACEHOLDER_HASH, 0, None);
    descriptor_info(info, b.quorum_cert().certified_block().clone(), n)
}
fn descriptor_info(info: BlockInfo, parent: BlockInfo, n: usize) -> QuorumCert {
    let vote = VoteData::new(info, parent);
    QuorumCert::new(
        vote,
        LedgerInfoWithSignatures::new(
            LedgerInfo::new(BlockInfo::empty(), HashValue::zero()),
            AggregateSignature::new(BitVec::with_num_bits(n as u16), None),
        ),
    )
}

/// Epoch-specific admission rules also used by the ordinary round manager.
pub(crate) struct ProposalPolicy {
    pub(crate) filter: BlockTransactionFilterConfig,
    pub(crate) quorum_store: bool,
    pub(crate) validator: ValidatorTxnConfig,
    pub(crate) randomness: OnChainRandomnessConfig,
    pub(crate) jwk: OnChainJWKConsensusConfig,
    pub(crate) chunky_dkg: OnChainChunkyDKGConfig,
}

pub(crate) struct Engine {
    journal: Arc<Journal>,
    sync_plan: Option<SyncPlan>,
    barrier: rules::Barrier,
    window: Option<u64>,
    last_range: HashMap<Author, Instant>,
    last_tail: Option<Instant>,
    epoch: Arc<EpochState>,
    peers: Vec<Author>,
    leader: Arc<dyn ProposerElection + Send + Sync>,
    reputation_lag: Option<u64>,
    failed_limit: usize,
    policy: ProposalPolicy,
    lookahead: lookahead::Lookahead,
    store: Arc<BlockStore>,
    generator: Arc<ProposalGenerator>,
    net: Arc<NetworkSender>,
    cache: ProofCache,
    config: ConsensusConfig,
    genesis: Arc<QuorumCert>,
    slots: BTreeMap<u64, Slot>,
    current: u64,
    timer: Instant,
    height: u64,
    history: BTreeMap<u64, (u64, Block)>,
    proofs: BTreeMap<u64, LedgerInfoWithSignatures>,
    retry: usize,
    own_index: usize,
    repair: repair::Repair,
    execution_progress: (u64, Instant),
    last_reply: HashMap<Author, Instant>,
    last_share: HashMap<Author, Instant>,
    reads: Arc<tokio::sync::Semaphore>,
}

impl Engine {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        epoch: Arc<EpochState>,
        store: Arc<BlockStore>,
        generator: ProposalGenerator,
        leader: Arc<dyn ProposerElection + Send + Sync>,
        onchain: &OnChainConsensusConfig,
        policy: ProposalPolicy,
        net: Arc<NetworkSender>,
        cache: ProofCache,
        config: ConsensusConfig,
        journal: Arc<Journal>,
    ) -> Result<Self> {
        let peers = epoch.verifier.get_ordered_account_addresses();
        let verifier = &epoch.verifier;
        ensure!(
            !peers.is_empty()
                && peers.len() <= u16::MAX as usize
                && peers.contains(&net.author())
                && peers
                    .iter()
                    .collect::<std::collections::BTreeSet<_>>()
                    .len()
                    == peers.len()
                && peers
                    .iter()
                    .all(|p| verifier.get_voting_power(p).is_some_and(|w| w > 0))
                && verifier.sum_voting_power(peers.iter())? == verifier.total_voting_power()
                && verifier.quorum_voting_power() == 2 * verifier.total_voting_power() / 3 + 1,
            "invalid Simple-IT stake committee"
        );
        let genesis = journal.genesis.clone();
        let root = store.ordered_root();
        let mut history = BTreeMap::new();
        let mut height = 0;
        if root.round() > 0 {
            let (h, block) = journal
                .ordered(root.round())?
                .ok_or_else(|| anyhow::anyhow!("missing restart root"))?;
            ensure!(block.id() == root.id(), "restart root mismatch");
            height = h;
            history.insert(root.round(), (h, block));
            count("restart");
        }
        let slots = journal.restore(
            root.round().saturating_sub(WINDOW),
            net.author(),
            epoch.epoch,
            verifier,
        )?;
        let current = root
            .round()
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("round overflow"))?;
        info!(
            epoch = epoch.epoch,
            validators = peers.len(),
            "[SimpleIT] starting Forge ordering"
        );
        Ok(Self {
            sync_plan: None,
            barrier: rules::Barrier::default(),
            window: onchain.window_size(),
            last_range: HashMap::new(),
            last_tail: None,
            epoch,
            leader,
            reputation_lag: matches!(
                onchain.proposer_election_type(),
                ProposerElectionType::LeaderReputation(_)
            )
            .then(|| onchain.leader_reputation_exclude_round()),
            failed_limit: onchain.max_failed_authors_to_store(),
            policy,
            lookahead: lookahead::Lookahead::default(),
            own_index: peers
                .iter()
                .position(|p| *p == net.author())
                .expect("checked committee"),
            peers,
            store,
            generator: Arc::new(generator),
            net,
            cache,
            config,
            genesis,
            journal,
            slots,
            current,
            timer: Instant::now(),
            height,
            history,
            proofs: BTreeMap::new(),
            retry: 0,
            repair: repair::Repair::default(),
            execution_progress: (0, Instant::now()),
            last_reply: HashMap::new(),
            last_share: HashMap::new(),
            reads: Arc::new(tokio::sync::Semaphore::new(2)),
        })
    }

    fn wire(&self, r: u64, body: Body) -> ConsensusMsg {
        Message::wire(&self.journal, self.epoch.epoch, r, body)
    }

    fn descriptor(&self, b: &Block) -> QuorumCert {
        descriptor(b, self.peers.len())
    }

    fn parent(&self, r: u64) -> Option<Arc<QuorumCert>> {
        if r == 0 {
            return Some(self.genesis.clone());
        }
        if let Some((_, b)) = self.history.get(&r) {
            return Some(Arc::new(self.descriptor(b)));
        }
        let slot = self.slots.get(&r)?;
        if !slot.state.safe {
            return None;
        }
        Some(Arc::new(
            self.descriptor(slot.data.get(&slot.state.delivered?)?),
        ))
    }

    fn safe_parent(&self, r: u64, p: u64) -> bool {
        let root = self.store.ordered_root().round();
        if p < root || p >= r {
            return false;
        }
        rules::can_extend(
            root,
            p,
            r,
            self.parent(p).is_some(),
            (p + 1..r).all(|i| self.slots.get(&i).is_some_and(|s| s.state.disabled)),
        )
    }

    // Live ECHO admission always checks the election. A repair may be
    // hundreds of rounds beyond our execution tip. Reading local reputation
    // there would seed the live election cache with a different history.
    fn validate(&self, r: u64, data: BlockData, source: Evidence) -> Result<Block> {
        let live = matches!(source, Evidence::Leader) || self.reputation_lag.is_none();
        ensure!(
            matches!(
                data.block_type(),
                BlockType::Proposal { .. } | BlockType::ProposalExt(_)
            ) && data.round() == r
                && data.quorum_cert().certified_block().round() < r
                && data.epoch() == self.epoch.epoch
                && data.author().is_some_and(|a| self.peers.contains(&a))
                && (!live || data.author() == Some(self.leader.get_valid_proposer(r))),
            "invalid leader or proposal"
        );
        let block = Block::for_reliable_broadcast(data);
        block.verify_well_formed()?;
        if block.quorum_cert().certified_block().round() == 0 {
            ensure!(
                block.quorum_cert() == self.genesis.as_ref(),
                "wrong genesis descriptor"
            );
        }
        let policy = &self.policy;
        ensure!(
            policy.validator.enabled()
                || !matches!(block.block_data().block_type(), BlockType::ProposalExt(_)),
            "validator transactions disabled"
        );
        let txns = block.validator_txns().map_or(&[][..], Vec::as_slice);
        let count = txns.len() as u64;
        ensure!(
            count <= policy.validator.per_block_limit_txn_count(),
            "too many validator transactions"
        );
        let bytes = txns
            .iter()
            .fold(0u64, |n, txn| n.saturating_add(txn.size_in_bytes() as u64));
        ensure!(
            bytes <= policy.validator.per_block_limit_total_bytes(),
            "oversize validator transactions"
        );
        let payload = block
            .payload()
            .ok_or_else(|| anyhow::anyhow!("missing payload"))?;
        ensure!(
            block.opt_batch_stats().0 == 0,
            "requires inline data or a proof of store"
        );
        let qs = &self.config.quorum_store;
        ensure!(
            (payload.len() as u64).saturating_add(count) <= self.config.max_receiving_block_txns
                && (payload.size() as u64).saturating_add(bytes)
                    <= self.config.max_receiving_block_bytes,
            "oversize block"
        );
        payload.verify(
            &self.epoch.verifier,
            &self.cache,
            policy.quorum_store,
            qs.enable_opt_qs_v2_payload_rx,
            qs.receiver_max_batch_txns as u64,
            qs.receiver_max_batch_bytes as u64,
        )?;
        for txn in txns {
            ensure!(
                crate::util::is_vtxn_expected(
                    &policy.randomness,
                    &policy.jwk,
                    &policy.chunky_dkg,
                    txn
                ),
                "unexpected validator transaction"
            );
            txn.verify(&self.epoch.verifier)?;
        }
        // Local filters govern new proposals. A node must still be able to
        // recover a prefix already decided by the committee.
        if !matches!(source, Evidence::CertifiedPath) {
            self.store
                .check_denied_inline_transactions(&block, &policy.filter)?;
        }
        let parent = block.quorum_cert().certified_block().round();
        let failed = block
            .block_data()
            .failed_authors()
            .ok_or_else(|| anyhow::anyhow!("missing skipped leaders"))?;
        let start = (parent + 1).max(r.saturating_sub(self.failed_limit as u64));
        ensure!(
            failed.len() as u64 == r - start
                && failed
                    .iter()
                    .zip(start..r)
                    .all(|((round, author), expected)| {
                        *round == expected
                            && self.peers.contains(author)
                            && (!live || self.leader.is_valid_proposer(*author, *round))
                    }),
            "incorrect skipped leaders"
        );
        if let Evidence::Delivered(id) = source {
            ensure!(block.id() == id, "wrong repair digest");
        }
        Ok(block)
    }

    fn cast(&mut self, r: u64, signal: Signal) {
        assert!(self.barrier.active(), "cannot send during recovery");
        let mut next = Some(signal);
        while let Some(s) = next {
            let slot = self.slots.entry(r).or_default();
            if !slot.state.record(s) {
                return;
            }
            self.journal
                .save_send(r, slot)
                .expect("cannot broadcast without durable send lock");
            count("vote_cast");
            if let Signal::Echo(id) = s {
                if slot.proposed {
                    let data = slot.data[&id].block_data().clone();
                    self.net
                        .broadcast_without_self(self.wire(r, Body::Proposal(Box::new(data))));
                }
            }
            let slot = self.slots.get_mut(&r).expect("recorded slot");
            next = slot
                .state
                .receive(self.net.author(), s, &self.epoch.verifier);
            self.net.broadcast_without_self(self.wire(r, Body::Vote(s)));
        }
    }

    fn proposal(&mut self, peer: Author, r: u64, data: BlockData) -> Result<()> {
        ensure!(data.author() == Some(peer), "proposal from wrong peer");
        // Do not let far-future traffic populate the reputation cache before
        // we have its committed prefix. Replay can supply the proposal later.
        ensure!(
            r <= self.current || (r == self.current.saturating_add(1) && self.can_elect_ahead(r)),
            "premature election"
        );
        let slot = self.slots.entry(r).or_default();
        if !slot.state.can_echo() || slot.deferred_echo.is_some() {
            return Ok(());
        }
        let b = self.validate(r, data, Evidence::Leader)?;
        let id = b.id();
        let slot = self.slots.entry(r).or_default();
        slot.proposed = peer == self.net.author();
        slot.data.insert(id, b);
        if r > self.current && !slot.proposed && !self.config.enable_optimistic_proposal_rx {
            // The wire format is also used by ordinary leaders one round
            // ahead of us. Hold their validated body until round entry.
            slot.deferred_echo = Some(id);
        } else {
            self.cast(r, Signal::Echo(id));
        }
        Ok(())
    }

    // BlockStore waits for a proposal timestamp. Never put the sole actor
    // to sleep on a leader's future timestamp. Reconsider it on each tick.
    fn due(block: &Block) -> bool {
        u128::from(block.timestamp_usecs()) <= aptos_infallible::duration_since_epoch().as_micros()
    }

    async fn insert(&self, block: &Block) -> Result<()> {
        let b = self.store.insert_block(block.clone()).await?;
        b.set_qc(Arc::new(self.descriptor(block)));
        Ok(())
    }

    async fn order(&mut self, tip: &Block) -> Result<()> {
        let mut path = Vec::new();
        let root = self.store.ordered_root();
        let mut child = tip.clone();
        while child.round() > root.round() {
            let parent = child.parent_id();
            path.push(child);
            if parent == root.id() {
                break;
            }
            let b = self
                .store
                .get_block(parent)
                .ok_or_else(|| anyhow::anyhow!("missing ancestor"))?;
            child = b.block().clone();
        }
        ensure!(
            path.last().is_some_and(|b| b.parent_id() == root.id()),
            "nonextending commit"
        );
        let info = tip.gen_block_info(*ACCUMULATOR_PLACEHOLDER_HASH, 0, None);
        let proof = WrappedLedgerInfo::new(
            VoteData::new(info.clone(), tip.quorum_cert().certified_block().clone()),
            LedgerInfoWithSignatures::new(
                LedgerInfo::new(info, HashValue::zero()),
                AggregateSignature::empty(),
            ),
        );
        self.journal
            .save_path(self.height, path.iter().rev())
            .expect("cannot execute without durable path");
        self.store.send_for_execution(proof).await?;
        self.record_path(path.into_iter().rev(), tip.round(), "ordered");
        Ok(())
    }

    fn record_path(&mut self, path: impl Iterator<Item = Block>, tip: u64, event: &str) {
        for block in path {
            self.height += 1;
            self.history.insert(block.round(), (self.height, block));
            count(event);
        }
        while self.history.len() > HISTORY {
            self.history.pop_first();
        }
        // Retain our own signals for recently disconnected peers.
        self.slots = self.slots.split_off(&tip.saturating_sub(WINDOW));
    }

    async fn drive(&mut self) -> Result<()> {
        ensure!(self.barrier.active(), "inactive actor");
        loop {
            let r = self.current;
            // A late RBC delivery can make a previously skipped ancestor safe.
            let lower = self.store.ordered_root().round() + 1;
            for k in lower..=r {
                let Some(slot) = self.slots.get(&k) else {
                    continue;
                };
                let Some(block) = slot.state.delivered.and_then(|id| slot.data.get(&id)) else {
                    continue;
                };
                if !slot.state.safe {
                    let p = block.quorum_cert().certified_block().round();
                    if !Self::due(block)
                        || !self.safe_parent(k, p)
                        || self.parent(p).as_deref() != Some(block.quorum_cert())
                    {
                        continue;
                    }
                    self.insert(block).await?;
                    self.slots.entry(k).or_default().state.safe = true;
                }
                let slot = &self.slots[&k];
                if rules::should_vote(k, r, slot.state.safe, slot.state.undecided()) {
                    self.cast(k, Signal::Commit);
                }
                let slot = &self.slots[&k];
                if rules::can_order(slot.state.safe, slot.state.committed) {
                    let tip = slot.data[&slot.state.delivered.expect("delivered")].clone();
                    self.order(&tip).await?;
                }
            }
            if self.store.ordered_root().round() >= r {
                self.advance(r + 1);
                continue;
            }
            let slot = self.slots.entry(r).or_default();
            if (slot.state.safe && !slot.state.undecided()) || slot.state.disabled {
                self.advance(r + 1);
                continue;
            }
            if self.publish_proposal()? {
                continue;
            }
            self.prepare_proposal();
            return Ok(());
        }
    }

    fn advance(&mut self, r: u64) {
        let voted = self.slots.get(&self.current).is_some_and(|s| {
            s.state.safe && !s.state.disabled && s.state.sent.contains(&Signal::Commit)
        });
        self.lookahead.advance(r, voted);
        self.current = r;
        self.timer = Instant::now();
        if let Some(id) = self.slots.get_mut(&r).and_then(|s| s.deferred_echo.take()) {
            self.cast(r, Signal::Echo(id));
        }
        count("entered");
    }

    // Keep a bounded window of real execution certificates, so a large
    // catch-up can be split at independently authenticated boundaries.
    fn remember_proof(&mut self) {
        let cert = self.store.highest_commit_cert();
        let round = cert.commit_info().round();
        if round > 0 && !self.proofs.contains_key(&round) {
            self.retain_proof(cert.ledger_info().clone());
        }
    }

    fn retain_proof(&mut self, proof: LedgerInfoWithSignatures) {
        self.journal
            .proof(&proof)
            .expect("could not persist execution certificate");
        self.proofs.insert(proof.commit_info().round(), proof);
        while self.proofs.len() > HISTORY {
            self.proofs.pop_first();
        }
    }

    async fn serve(&mut self, peer: Author, after: u64, version: u64) {
        if self
            .last_reply
            .get(&peer)
            .is_some_and(|t| t.elapsed() < Duration::from_millis(150))
        {
            return;
        }
        self.remember_proof();
        // The requester may already have ordered this prefix and only
        // need the execution proof. Do not replay ordering in that case.
        let cert = self.store.highest_commit_cert();
        let round = cert.commit_info().round();
        if round > 0 && round <= after {
            self.last_reply.insert(peer, Instant::now());
            self.net
                .send(
                    self.wire(round, Body::Decision(Box::new(cert.ledger_info().clone()))),
                    vec![peer],
                )
                .await;
            return;
        }
        // Keep long repairs in one authenticated segment when possible.
        let budget = if round.saturating_sub(after) >= 64 {
            16_000_000
        } else {
            2_000_000
        };
        // A bounded number of concurrent reads prevents repair requests
        // from queueing an unbounded number of large block chains.
        let Ok(permit) = self.reads.clone().try_acquire_owned() else {
            return;
        };
        self.last_reply.insert(peer, Instant::now());
        let journal = self.journal.clone();
        let net = self.net.clone();
        let epoch = self.epoch.epoch;
        let window = self.window;
        tokio::spawn(async move {
            let _permit = permit;
            let reader = journal.clone();
            match tokio::task::spawn_blocking(move || {
                let _timer = repair_timer("archive_read");
                if let Ok(Some(body)) = reader.direct(after, version, round, window) {
                    let Body::Direct(_, _, proof, _) = &body else {
                        unreachable!()
                    };
                    let r = proof.commit_info().round();
                    let mut response = vec![body];
                    if reader.keys.registry.is_none() && r < round && round - r <= WINDOW {
                        if let Ok(tail) = reader.segments(r, round, 2_000_000) {
                            response.extend(tail);
                        }
                    }
                    count("direct_served");
                    return Ok(response);
                }
                reader.segments(after, round, budget)
            })
            .await
            {
                Ok(Ok(replies)) => {
                    for (i, body) in replies.into_iter().enumerate() {
                        let (Body::History(_, ref proof, _) | Body::Direct(_, _, ref proof, _)) =
                            body
                        else {
                            unreachable!()
                        };
                        let msg = Message::wire(&journal, epoch, proof.commit_info().round(), body);
                        if !bcs::serialized_size(&msg).is_ok_and(|n| n <= 32 * 1024 * 1024) {
                            count("archive_oversize");
                            break;
                        }
                        if i > 0 {
                            count("archive_tail");
                        }
                        count("archive_served");
                        net.send(msg, vec![peer]).await;
                    }
                },
                _ => count("archive_error"),
            }
        });
    }

    async fn recover(
        &mut self,
        prefix: Vec<journal::Link>,
        chain: Vec<BlockData>,
        proof: LedgerInfoWithSignatures,
        certificate: Option<Box<checkpoint::Certificate>>,
    ) -> Result<()> {
        let root = self.store.ordered_root();
        let tip = proof.commit_info();
        ensure!(
            tip.epoch() == self.epoch.epoch
                && tip.round() > root.round()
                && !chain.is_empty()
                && tip.round() < u64::MAX
                && chain.len().saturating_add(prefix.len()) <= HISTORY
                && (prefix.is_empty() || certificate.is_some())
                && chain[0].parent_id() == prefix.last().map_or(root.id(), |l| l.id),
            "stale history"
        );
        let proof_timer = repair_timer("proof");
        proof.verify_signatures(&self.epoch.verifier)?;
        ensure!(
            certificate.is_some() || self.journal.keys.registry.is_none(),
            "missing required SLH checkpoint"
        );
        let certificate = if let Some(cert) = certificate {
            let epoch = self.epoch.clone();
            let keys = self.journal.keys.clone();
            let genesis = self.genesis.certified_block().id();
            let target = proof.ledger_info().clone();
            let cert = tokio::task::spawn_blocking(move || {
                cert.verify(&target, &epoch, genesis, &keys)?;
                Ok::<_, anyhow::Error>(cert)
            })
            .await??;
            Some(cert)
        } else {
            None
        };
        drop(proof_timer);
        let validate_timer = repair_timer("validate_path");
        let mut expected = self
            .parent(root.round())
            .ok_or_else(|| anyhow::anyhow!("missing root"))?;
        let mut point = self.journal.point(root.round())?;
        ensure!(point.height == self.height, "wrong local prefix");
        for link in &prefix {
            let parent = expected.certified_block();
            ensure!(
                parent.round() < link.round
                    && link.round < tip.round()
                    && parent.timestamp_usecs() < link.timestamp,
                "invalid compact history"
            );
            point = point.extend(*link)?;
            expected = Arc::new(descriptor_info(
                link.info(self.epoch.epoch, *ACCUMULATOR_PLACEHOLDER_HASH, 0),
                parent.clone(),
                self.peers.len(),
            ));
        }
        // Independent payload checks may run in parallel. Preserve input
        // order and check every parent link before publishing any result.
        let blocks = chain
            .into_par_iter()
            .with_min_len(8)
            .map(|data| self.validate(data.round(), data, Evidence::CertifiedPath))
            .collect::<Result<Vec<_>>>()?;
        for block in &blocks {
            ensure!(
                block.quorum_cert() == expected.as_ref(),
                "history link mismatch"
            );
            ensure!(Self::due(block), "history timestamp ahead of local clock");
            point = point.extend(journal::Link::block(block))?;
            expected = Arc::new(self.descriptor(block));
        }
        ensure!(
            expected.certified_block().match_ordered_only(tip),
            "history not covered by proof"
        );
        drop(validate_timer);
        let anchored = certificate.is_some();
        if let Some(cert) = certificate {
            ensure!(
                cert.point == point,
                "checkpoint does not extend local prefix"
            );
            self.journal.put(journal::CHECKPOINT, tip.round(), &cert)?;
            count("checkpoint_verified_repair");
        }
        let incoming = prefix.len() + blocks.len();
        if rules::use_state_sync(
            self.store.highest_commit_cert().commit_info().version(),
            tip.version(),
            incoming,
            proof.ledger_info().ends_epoch(),
            anchored,
        ) {
            // Include ordered ancestors that the pipeline will abort. An
            // overlapping local commit is safe because publication is idempotent.
            let committed = self.store.commit_root();
            let executed_height = if committed.round() == 0 {
                0
            } else {
                let (h, b) = self
                    .journal
                    .ordered(committed.round())?
                    .ok_or_else(|| anyhow::anyhow!("missing committed prefix"))?;
                ensure!(b.id() == committed.id(), "wrong committed prefix");
                h
            };
            let span = rules::sync_range(executed_height, self.height, incoming as u64);
            // Missing window ancestry is still safe to replay before abort.
            if let (Some(span), Ok((root, window))) = (
                span,
                self.store
                    .simple_it_window(&proof, (*expected).clone(), &blocks),
            ) {
                let _timer = repair_timer("persist_plan");
                self.journal
                    .save_compact(self.height, &prefix, blocks.iter())
                    .expect("cannot sync without durable path");
                self.journal
                    .proof(&proof)
                    .expect("cannot sync without durable execution certificate");
                self.journal.prepare_sync(proof.ledger_info(), span)?;
                let ticket = self
                    .barrier
                    .begin(self.epoch.epoch, tip.round())
                    .expect("single recovery owner");
                self.sync_plan = Some(SyncPlan {
                    ticket,
                    compact: prefix.len() as u64,
                    root,
                    window,
                    path: blocks,
                });
                return Ok(());
            }
            count("sync_window_unavailable");
        }
        ensure!(prefix.is_empty(), "cannot replay missing bodies");
        let _timer = repair_timer("replay_submit");
        for block in &blocks {
            self.insert(block).await?;
        }
        self.order(blocks.last().expect("nonempty")).await?;
        if tip.round() >= self.current {
            self.advance(tip.round() + 1);
        }
        self.retain_proof(proof.clone());
        let net = self.net.clone();
        tokio::spawn(async move {
            net.send_commit_proof(proof).await;
        });
        count("recovered");
        Ok(())
    }

    fn finish_sync(&mut self, plan: SyncPlan) {
        let proof = plan.root.commit_cert.ledger_info();
        let tip = proof.commit_info().round();
        assert_eq!(self.store.ordered_root().id(), proof.commit_info().id());
        assert_eq!(self.store.commit_root().id(), proof.commit_info().id());
        if plan.compact > 0 {
            self.history.clear();
            self.height += plan.compact;
            for _ in 0..plan.compact {
                count("state_synced_blocks");
            }
            count("direct_installed");
        }
        self.record_path(plan.path.into_iter(), tip, "state_synced_blocks");
        self.retain_proof(proof.clone());
        // Discard speculative votes, safety flags, deferred ECHOs and
        // election decisions. Restore only our durable sends, like restart.
        self.slots = self
            .journal
            .restore(
                tip + 1,
                self.net.author(),
                self.epoch.epoch,
                &self.epoch.verifier,
            )
            .expect("cannot resume without durable locks");
        self.current = tip + 1;
        self.timer = Instant::now();
        assert!(self.barrier.finish(plan.ticket, self.epoch.epoch, tip));
        self.restore_relays();
        self.execution_progress = (tip, Instant::now());
        count("state_synced");
        count("recovered");
    }

    async fn process(
        &mut self,
        peer: Author,
        msg: Message,
        checkpoints: &mpsc::Sender<checkpoint::Event>,
    ) -> Result<()> {
        let r = msg.round;
        let root = self.store.ordered_root().round();
        ensure!(self.barrier.active(), "inactive receiver");
        self.authenticate(peer, &msg)?;
        if self.journal.auth.is_some() {
            count("message_verified");
        }
        match msg.body {
            Body::Probe(after) => {
                let tip = self.store.commit_root().round();
                if rules::needs_sync(after, tip) {
                    self.net
                        .send(
                            self.wire(
                                r,
                                Body::Ahead(tip, self.journal.anchor(tip)?.unwrap_or_default()),
                            ),
                            vec![peer],
                        )
                        .await;
                }
            },
            Body::Ahead(tip, anchor) => {
                // Do not stream history to a node while its inbound link is down.
                if rules::needs_sync(self.store.commit_root().round(), tip) && r <= self.current {
                    self.repair.advertise(peer, tip, anchor);
                }
            },
            Body::Sync(after, version) => self.serve(peer, after, version).await,
            Body::Decision(proof) => {
                let tip = proof.commit_info();
                if tip.round() == r
                    && rules::decision_matches(
                        self.store.commit_root().round(),
                        root,
                        r,
                        tip.epoch() == self.epoch.epoch,
                        self.history
                            .get(&r)
                            .is_some_and(|(_, b)| b.id() == tip.id()),
                    )
                {
                    proof.verify_signatures(&self.epoch.verifier)?;
                    let net = self.net.clone();
                    tokio::spawn(async move {
                        net.send_commit_proof(*proof).await;
                    });
                    count("execution_repaired");
                }
            },
            Body::Direct(prefix, chain, proof, certificate) => {
                ensure!(
                    r == proof.commit_info().round() && !prefix.is_empty(),
                    "wrong direct round"
                );
                if r > root {
                    self.recover(prefix, chain, *proof, Some(certificate))
                        .await?;
                }
            },
            Body::History(chain, proof, certificate) => {
                ensure!(r == proof.commit_info().round(), "wrong history round");
                if r > root {
                    self.recover(vec![], chain, *proof, certificate).await?;
                }
            },
            Body::RequestShare => {
                if checkpoint::collectors(&self.peers, &self.epoch.verifier, r).contains(&peer)
                    && !self
                        .last_share
                        .get(&peer)
                        .is_some_and(|time| time.elapsed() < Duration::from_millis(250))
                {
                    self.last_share.insert(peer, Instant::now());
                    if let Some(share) =
                        self.journal.read::<checkpoint::Share>(journal::SHARE, r)?
                    {
                        self.net
                            .send(self.wire(r, Body::Checkpoint(Box::new(share))), vec![peer])
                            .await;
                        count("share_replayed");
                    }
                }
            },
            Body::Checkpoint(s) => {
                if r <= self.current.saturating_add(WINDOW)
                    && r.saturating_add(HISTORY as u64) >= root
                {
                    if checkpoints
                        .try_send(checkpoint::Event::Receive(peer, r, *s))
                        .is_err()
                    {
                        count("checkpoint_queue_full");
                    }
                }
            },
            Body::ReplayRange(n) => self.reply_range(peer, r, n).await?,
            Body::ReplayVotes(rows) => {
                ensure!(recovery::valid_batch(r, &rows), "invalid replay response");
                for (k, sent) in rows {
                    if k > root && k <= self.current.saturating_add(WINDOW) {
                        for signal in sent {
                            self.receive_vote(peer, k, signal);
                        }
                    }
                }
            },
            Body::Replay => {
                // Replay exactly what we durably sent, even after pruning
                // the in-memory slot. Never sign or cast on this path.
                if let Some((sent, echoed)) = self.journal.replay(r)? {
                    for signal in sent {
                        self.net
                            .send(self.wire(r, Body::Vote(signal)), vec![peer])
                            .await;
                    }
                    if let Some(data) = echoed.filter(|b| b.author() == Some(self.net.author())) {
                        self.net
                            .send(self.wire(r, Body::Proposal(Box::new(data))), vec![peer])
                            .await;
                    }
                }
            },
            Body::Fetch(id) => {
                let block = if let Some(block) = self.slots.get(&r).and_then(|s| s.data.get(&id)) {
                    Some(block.clone())
                } else {
                    self.journal.ordered(r)?.map(|(_, b)| b).or(self
                        .journal
                        .replay(r)?
                        .and_then(|(_, b)| b.map(Block::for_reliable_broadcast)))
                };
                if let Some(block) = block.filter(|b| b.id() == id) {
                    self.net
                        .send(
                            self.wire(r, Body::Data(Box::new(block.block_data().clone()))),
                            vec![peer],
                        )
                        .await;
                }
            },
            _ if r <= root || r > self.current.saturating_add(WINDOW) => {},
            Body::Vote(s) => self.receive_vote(peer, r, s),
            Body::Proposal(data) => self.proposal(peer, r, *data)?,
            Body::Data(data) => {
                // A relayed payload can satisfy an already delivered digest.
                // It can never authorize an ECHO or contribute another vote.
                if let Some(id) = self.slots.get(&r).and_then(|s| s.state.delivered) {
                    if !self.slots[&r].data.contains_key(&id) {
                        let b = self.validate(r, *data, Evidence::Delivered(id))?;
                        self.slots.entry(r).or_default().data.insert(id, b);
                    }
                }
            },
        }
        Ok(())
    }

    fn timeout_deadline(&self) -> Option<Instant> {
        if self
            .slots
            .get(&self.current)
            .is_some_and(|s| !s.state.undecided())
        {
            return None;
        }
        let ms = rules::deadline_ms(
            self.config.round_initial_timeout_ms,
            self.current
                .saturating_sub(self.store.ordered_root().round()),
            self.peers.len() as u64,
        );
        self.timer.checked_add(Duration::from_millis(ms))
    }

    async fn tick(&mut self) {
        self.remember_proof();
        let r = self.current;
        let root = self.store.ordered_root().round();
        let executed = self.store.commit_root().round();
        if executed > self.execution_progress.0 {
            self.execution_progress = (executed, Instant::now());
        }
        let base = Duration::from_millis(self.config.round_initial_timeout_ms);
        let round_stalled = self.timer.elapsed() >= base;
        // A busy ordering pipeline can keep resetting the round timer even
        // though execution is stuck. Probe on either independent deadline.
        let through = self.repair.replay_through(r, &self.epoch.verifier);
        let behind = through > r;
        if !behind
            && !round_stalled
            && (executed >= root || self.execution_progress.1.elapsed() < base)
        {
            return;
        }
        // Repair remains on the base timer even during timeout backoff.
        self.retry = self.retry.wrapping_add(1);
        let targets = repair::probes(&self.peers, self.own_index, self.retry);
        if !targets.is_empty() {
            self.net
                .send(self.wire(r, Body::Probe(executed)), targets)
                .await;
        }
        if let Some(source) = self.repair.request(root, executed, Instant::now()) {
            count("repair_requested");
            self.net
                .send(
                    self.wire(
                        r,
                        Body::Sync(
                            root,
                            self.store.highest_commit_cert().commit_info().version(),
                        ),
                    ),
                    vec![source],
                )
                .await;
        }
        let peer = self.peers[self.retry % self.peers.len()];
        if !behind && !round_stalled {
            return;
        }
        for (&k, slot) in self.slots.range(root + 1..=through) {
            if let Some(id) = slot.state.delivered {
                if !slot.data.contains_key(&id) {
                    self.net
                        .send(self.wire(k, Body::Fetch(id)), vec![peer])
                        .await;
                }
            }
        }
        // Ask each original signer for a bounded batch. Evidence of
        // lag changes request timing only, never any voting predicate.
        if behind
            && self
                .last_tail
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(300))
        {
            self.last_tail = Some(Instant::now());
            let n = (through - r + 1).min(u64::from(recovery::BATCH)) as u8;
            self.net
                .broadcast_without_self(self.wire(r, Body::ReplayRange(n)));
            count("tail_replay_requested");
        }
        if round_stalled && self.retry.is_multiple_of(4) {
            self.net.broadcast_without_self(self.wire(r, Body::Replay));
            // A leader may extend a late safe parent that we skipped. A
            // current-round replay alone cannot restore that parent's READYs.
            if r > root + 1 {
                let missing = root + 1 + ((self.retry / 4) as u64 % (r - root - 1));
                self.net
                    .broadcast_without_self(self.wire(missing, Body::Replay));
            }
        }
    }

    fn restore_relays(&mut self) {
        // A large validator may have crashed after its own ECHO or
        // TIMEOUT reached disk but before it cast READY or ACCEPT.
        let root = self.store.ordered_root().round();
        let pending: Vec<_> = self
            .slots
            .range_mut(root + 1..)
            .flat_map(|(&r, slot)| {
                std::mem::take(&mut slot.restored_relays)
                    .into_iter()
                    .map(move |s| (r, s))
            })
            .collect();
        for (r, s) in pending {
            self.cast(r, s);
        }
    }

    pub(crate) async fn run(
        mut self,
        mut rx: mpsc::Receiver<(Author, Message)>,
        mut stop: oneshot::Receiver<oneshot::Sender<()>>,

        key: Arc<bls12381::PrivateKey>,
        interval: u64,
    ) {
        self.restore_relays();
        let mut buffer = recovery::Buffer::default();
        let (tx, events) = mpsc::channel(2048);
        tokio::spawn(checkpoint::run(
            self.epoch.clone(),
            self.genesis.certified_block().id(),
            key,
            self.net.clone(),
            events,
            interval,
            self.journal.clone(),
        ));
        let mut tick = tokio::time::interval(Duration::from_millis(150));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            // Once aborted, the old tree can never be used for voting or
            // execution. Retry only the pinned, independently verified target.
            // Let an in-flight database operation finish before epoch shutdown.
            if let Some(plan) = self.sync_plan.take() {
                self.lookahead.cancel();
                self.journal
                    .paused
                    .store(true, std::sync::atomic::Ordering::Release);
                if !self.transfer(&plan, &mut rx, &mut stop, &mut buffer).await {
                    return;
                }
                self.finish_sync(plan);
                self.journal
                    .paused
                    .store(false, std::sync::atomic::Ordering::Release);
                self.journal.wake.notify_one();
            }
            let deadline = self.timeout_deadline();
            tokio::select! {
                close=&mut stop => {
                    if let Ok(ack)=close {let _=ack.send(());}
                    return;
                },
                _=tick.tick()=>self.tick().await,
                result=self.lookahead.jobs.join_next(), if !self.lookahead.jobs.is_empty() => {
                    self.lookahead.complete(result);
                },
                _=async {
                    if let Some(at) = deadline { tokio::time::sleep_until(at).await; }
                    else { std::future::pending::<()>().await; }
                } => {
                    self.cast(self.current, Signal::Timeout);
                    count("timeout");
                },
                received=buffer.next(&mut rx)=>{
                    let Some((peer,msg))=received else{return;};
                    if let Err(e)=self.process(peer,msg,&tx).await {
                        count("rejected");
                        debug!(error=?e,"[SimpleIT] rejected message");
                    }
                }
            }
            if self.sync_plan.is_some() {
                continue;
            }
            if let Err(e) = self.drive().await {
                count("drive_error");
                warn!(error=?e,"[SimpleIT] failed to advance");
            }
        }
    }
}
