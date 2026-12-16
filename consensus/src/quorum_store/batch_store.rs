// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    network::QuorumStoreSender,
    quorum_store::{
        batch_requester::BatchRequester,
        counters,
        quorum_store_db::QuorumStoreStorage,
        types::{ensure_batch_metadata, Batch, PersistedValue, StorageMode},
        utils::TimeExpirations,
    },
};
use anyhow::bail;
use aptos_config::config::QuorumStoreConfig;
use aptos_consensus_types::{
    common::verify_batch_info_limits,
    proof_of_store::{BatchInfo, BatchInfoExt, SignedBatchInfo, TBatchInfo},
};
use aptos_crypto::{CryptoMaterialError, HashValue};
use aptos_executor_types::{ExecutorError, ExecutorResult};
use aptos_infallible::{duration_since_epoch, Mutex};
use aptos_logger::prelude::*;
use aptos_types::{transaction::SignedTransaction, validator_signer::ValidatorSigner, PeerId};
use dashmap::{
    mapref::entry::Entry::{Occupied, Vacant},
    DashMap,
};
use fail::fail_point;
use futures::{future::Shared, FutureExt};
use once_cell::sync::OnceCell;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::oneshot;

// Pub(crate) for testing only.
pub(crate) struct QuotaManager {
    memory_balance: usize,
    db_balance: usize,
    batch_balance: usize,
    // Recording the provided quotas for asserts.
    memory_quota: usize,
    db_quota: usize,
    batch_quota: usize,
}

impl QuotaManager {
    pub(crate) fn new(db_quota: usize, memory_quota: usize, batch_quota: usize) -> Self {
        assert!(db_quota >= memory_quota);
        Self {
            memory_balance: memory_quota,
            db_balance: db_quota,
            batch_balance: batch_quota,
            memory_quota,
            db_quota,
            batch_quota,
        }
    }

    pub(crate) fn update_quota(&mut self, num_bytes: usize) -> anyhow::Result<StorageMode> {
        if self.batch_balance == 0 {
            counters::EXCEEDED_BATCH_QUOTA_COUNT.inc();
            bail!("Batch quota exceeded ");
        }

        if self.db_balance >= num_bytes {
            self.batch_balance -= 1;
            self.db_balance -= num_bytes;

            if self.memory_balance >= num_bytes {
                self.memory_balance -= num_bytes;
                Ok(StorageMode::MemoryAndPersisted)
            } else {
                Ok(StorageMode::PersistedOnly)
            }
        } else {
            counters::EXCEEDED_STORAGE_QUOTA_COUNT.inc();
            bail!("Storage quota exceeded ");
        }
    }

    fn assert_quota(balance: usize, to_free: usize, quota: usize, kind: &str) {
        assert!(
            balance + to_free <= quota,
            "Balance {} + to_free {} more than {} quota {}",
            balance,
            to_free,
            kind,
            quota,
        );
    }

    pub(crate) fn free_quota(&mut self, num_bytes: usize, storage_mode: StorageMode) {
        Self::assert_quota(self.batch_balance, 1, self.batch_quota, "Batch");
        self.batch_balance += 1;

        Self::assert_quota(self.db_balance, num_bytes, self.db_quota, "DB");
        self.db_balance += num_bytes;

        if matches!(storage_mode, StorageMode::MemoryAndPersisted) {
            Self::assert_quota(self.memory_balance, num_bytes, self.memory_quota, "Memory");
            self.memory_balance += num_bytes;
        }
    }
}

/// Provides in memory representation of stored batches (strong cache), and allows
/// efficient concurrent readers.
pub struct BatchStore {
    epoch: OnceCell<u64>,
    last_certified_time: AtomicU64,
    db_cache: DashMap<HashValue, PersistedValue<BatchInfoExt>>,
    peer_quota: DashMap<PeerId, QuotaManager>,
    expirations: Mutex<TimeExpirations<HashValue>>,
    db: Arc<dyn QuorumStoreStorage>,
    memory_quota: usize,
    db_quota: usize,
    batch_quota: usize,
    validator_signer: ValidatorSigner,
    persist_subscribers: DashMap<HashValue, Vec<oneshot::Sender<PersistedValue<BatchInfoExt>>>>,
    expiration_buffer_usecs: u64,
}

impl BatchStore {
    pub(crate) fn new(
        epoch: u64,
        is_new_epoch: bool,
        last_certified_time: u64,
        db: Arc<dyn QuorumStoreStorage>,
        memory_quota: usize,
        db_quota: usize,
        batch_quota: usize,
        validator_signer: ValidatorSigner,
        expiration_buffer_usecs: u64,
    ) -> Arc<Self> {
        let db_clone = db.clone();
        let batch_store = Arc::new(Self {
            epoch: OnceCell::with_value(epoch),
            last_certified_time: AtomicU64::new(last_certified_time),
            db_cache: DashMap::new(),
            peer_quota: DashMap::new(),
            expirations: Mutex::new(TimeExpirations::new()),
            db,
            memory_quota,
            db_quota,
            batch_quota,
            validator_signer,
            persist_subscribers: DashMap::new(),
            expiration_buffer_usecs,
        });

        if is_new_epoch {
            let bs = batch_store.clone();
            tokio::task::spawn_blocking(move || {
                Self::load_batches_from_db_v1(
                    db_clone.clone(),
                    epoch,
                    last_certified_time,
                    expiration_buffer_usecs,
                    &bs,
                );
                Self::load_batches_from_db_v2(
                    db_clone,
                    epoch,
                    last_certified_time,
                    expiration_buffer_usecs,
                    &bs,
                );
            });
        } else {
            Self::load_batches_from_db_v1(
                db_clone.clone(),
                epoch,
                last_certified_time,
                expiration_buffer_usecs,
                &batch_store,
            );
            Self::load_batches_from_db_v2(
                db_clone,
                epoch,
                last_certified_time,
                expiration_buffer_usecs,
                &batch_store,
            );
        }

        batch_store
    }

    fn load_batches_from_db(
        current_epoch: u64,
        last_certified_time: u64,
        expiration_buffer_usecs: u64,
        batch_store: &BatchStore,
        is_v2: bool,
        db_content: HashMap<HashValue, PersistedValue<BatchInfoExt>>,
        delete_fn: impl FnOnce(Vec<HashValue>) + Send + 'static,
    ) {
        let label = if is_v2 { "v2" } else { "v1" };
        info!(
            epoch = current_epoch,
            "QS: Read {} batches from storage. Len: {}, Last Certified Time: {}",
            label,
            db_content.len(),
            last_certified_time
        );

        let mut expired_keys = Vec::new();
        let gc_timestamp = last_certified_time.saturating_sub(expiration_buffer_usecs);
        for (digest, value) in db_content {
            if value.epoch() < current_epoch || value.expiration() < gc_timestamp {
                expired_keys.push(digest);
                continue;
            }
            match Batch::<BatchInfoExt>::try_from(value).and_then(|batch| {
                batch.verify_with_digest(digest)?;
                Ok(batch)
            }) {
                Ok(batch) => {
                    batch_store
                        .insert_to_cache(&batch.into())
                        .expect("Storage limit exceeded upon BatchReader construction");
                },
                Err(error) => {
                    warn!(
                        "QS: Ignoring invalid {} batch {} from storage: {}",
                        label, digest, error
                    );
                    if let Err(error) = batch_store.db.delete_invalid_batch(&digest, is_v2) {
                        warn!(
                            "QS: Could not remove invalid {} batch {}: {}",
                            label, digest, error
                        );
                    }
                },
            }
        }

        info!(
            "QS: Batch store bootstrap expired {} keys len {}",
            label,
            expired_keys.len()
        );
        tokio::task::spawn_blocking(move || {
            delete_fn(expired_keys);
        });
    }

    fn load_batches_from_db_v1(
        db: Arc<dyn QuorumStoreStorage>,
        current_epoch: u64,
        last_certified_time: u64,
        expiration_buffer_usecs: u64,
        batch_store: &BatchStore,
    ) {
        let db_content = db
            .get_all_batches()
            .expect("failed to read v1 data from db");
        let db_content = db_content.into_iter().map(|(k, v)| (k, v.into())).collect();
        Self::load_batches_from_db(
            current_epoch,
            last_certified_time,
            expiration_buffer_usecs,
            batch_store,
            false,
            db_content,
            move |keys| {
                db.delete_batches(keys)
                    .expect("Deletion of expired keys should not fail");
            },
        );
    }

    fn load_batches_from_db_v2(
        db: Arc<dyn QuorumStoreStorage>,
        current_epoch: u64,
        last_certified_time: u64,
        expiration_buffer_usecs: u64,
        batch_store: &BatchStore,
    ) {
        let db_content = db
            .get_all_batches_v2()
            .expect("failed to read v2 data from db");
        Self::load_batches_from_db(
            current_epoch,
            last_certified_time,
            expiration_buffer_usecs,
            batch_store,
            true,
            db_content,
            move |keys| {
                db.delete_batches_v2(keys)
                    .expect("Deletion of expired keys should not fail");
            },
        );
    }

    fn epoch(&self) -> u64 {
        *self.epoch.get().expect("Epoch should always be set")
    }

    fn free_quota(&self, value: PersistedValue<BatchInfoExt>) {
        let mut quota_manager = self
            .peer_quota
            .get_mut(&value.author())
            .expect("No QuotaManager for batch author");
        quota_manager.free_quota(value.num_bytes() as usize, value.payload_storage_mode());
    }

    // Inserts a PersistedValue into the in-memory db_cache. If an entry with a higher
    // value is already in the db_cache, Ok(false) is returned. If there was no entry
    // Ok(true) is returned after the successful insertion. Finally, the method returns
    // an error if storage quota is exceeded (if in-memory quota is exceeded,
    // only the metadata is stored in the db-cache).
    // Note: holds db_cache entry lock (due to DashMap), while accessing peer_quota
    // DashMap. Hence, peer_quota reference should never be held while accessing the
    // db_cache to avoid the deadlock (if needed, order is db_cache, then peer_quota).
    pub(crate) fn insert_to_cache(
        &self,
        value: &PersistedValue<BatchInfoExt>,
    ) -> anyhow::Result<bool> {
        let digest = *value.digest();
        let author = value.author();
        let expiration_time = value.expiration();

        {
            // Acquire dashmap internal lock on the entry corresponding to the digest.
            let cache_entry = self.db_cache.entry(digest);

            if let Occupied(entry) = &cache_entry {
                match entry.get().expiration().cmp(&expiration_time) {
                    std::cmp::Ordering::Equal => return Ok(false),
                    std::cmp::Ordering::Greater => {
                        debug!(
                            "QS: already have the digest with higher expiration {}",
                            digest
                        );
                        return Ok(false);
                    },
                    std::cmp::Ordering::Less => {},
                }
            };
            let value_to_be_stored = if self
                .peer_quota
                .entry(author)
                .or_insert(QuotaManager::new(
                    self.db_quota,
                    self.memory_quota,
                    self.batch_quota,
                ))
                .update_quota(value.num_bytes() as usize)?
                == StorageMode::PersistedOnly
            {
                PersistedValue::new(value.batch_info().clone(), None)
            } else {
                value.clone()
            };

            match cache_entry {
                Occupied(entry) => {
                    let (k, prev_value) = entry.replace_entry(value_to_be_stored);
                    debug_assert!(k == digest);
                    self.free_quota(prev_value);
                },
                Vacant(slot) => {
                    slot.insert(value_to_be_stored);
                },
            }
        }

        // Add expiration for the inserted entry, no need to be atomic w. insertion.
        #[allow(clippy::unwrap_used)]
        {
            self.expirations.lock().add_item(digest, expiration_time);
        }
        Ok(true)
    }

    pub(crate) fn save(&self, value: &PersistedValue<BatchInfoExt>) -> anyhow::Result<bool> {
        let last_certified_time = self.last_certified_time();
        if value.expiration() > last_certified_time {
            fail_point!("quorum_store::save", |_| {
                // Skip caching and storing value to the db
                Ok(false)
            });
            counters::GAP_BETWEEN_BATCH_EXPIRATION_AND_CURRENT_TIME_WHEN_SAVE.observe(
                Duration::from_micros(value.expiration() - last_certified_time).as_secs_f64(),
            );

            return self.insert_to_cache(value);
        }
        counters::NUM_BATCH_EXPIRED_WHEN_SAVE.inc();
        bail!(
            "Incorrect expiration {} in epoch {}, last committed timestamp {}",
            value.expiration(),
            self.epoch(),
            last_certified_time,
        );
    }

    // pub(crate) for testing
    #[allow(clippy::unwrap_used)]
    pub(crate) fn clear_expired_payload(&self, certified_time: u64) -> Vec<HashValue> {
        // To help slow nodes catch up via execution without going to state sync we keep the blocks for 60 extra seconds
        // after the expiration time. This will help remote peers fetch batches that just expired but are within their
        // execution window.
        let expiration_time = certified_time.saturating_sub(self.expiration_buffer_usecs);
        let expired_digests = self.expirations.lock().expire(expiration_time);
        let mut ret = Vec::new();
        for h in expired_digests {
            let removed_value = match self.db_cache.entry(h) {
                Occupied(entry) => {
                    // We need to check up-to-date expiration again because receiving the same
                    // digest with a higher expiration would update the persisted value and
                    // effectively extend the expiration.
                    if entry.get().expiration() <= expiration_time {
                        self.persist_subscribers.remove(entry.get().digest());
                        Some(entry.remove())
                    } else {
                        None
                    }
                },
                Vacant(_) => unreachable!("Expired entry not in cache"),
            };
            // No longer holding the lock on db_cache entry.
            if let Some(value) = removed_value {
                self.free_quota(value);
                ret.push(h);
            }
        }
        ret
    }

    fn generate_signed_batch_info<T: TBatchInfo>(
        &self,
        batch_info: T,
    ) -> Result<SignedBatchInfo<T>, CryptoMaterialError> {
        fail_point!("quorum_store::create_invalid_signed_batch_info", |_| {
            Ok(SignedBatchInfo::new_with_signature(
                batch_info.clone(),
                self.validator_signer.author(),
                aptos_crypto::bls12381::Signature::dummy_signature(),
            ))
        });
        SignedBatchInfo::new(batch_info, &self.validator_signer)
    }

    fn persist_inner(
        &self,
        batch_info: BatchInfoExt,
        persist_request: PersistedValue<BatchInfoExt>,
    ) -> Option<SignedBatchInfo<BatchInfoExt>> {
        assert!(
            &batch_info == persist_request.batch_info(),
            "Provided batch info doesn't match persist request batch info"
        );
        match self.save(&persist_request) {
            Ok(needs_db) => {
                trace!("QS: sign digest {}", persist_request.digest());
                if needs_db {
                    if !batch_info.is_v2() {
                        let persist_request =
                            persist_request.try_into().expect("Must be a V1 batch");
                        #[allow(clippy::unwrap_in_result)]
                        self.db
                            .save_batch(persist_request)
                            .expect("Could not write to DB");
                    } else {
                        #[allow(clippy::unwrap_in_result)]
                        self.db
                            .save_batch_v2(persist_request)
                            .expect("Could not write to DB")
                    }
                }
                if !batch_info.is_v2() {
                    self.generate_signed_batch_info(batch_info.info().clone())
                        .ok()
                        .map(|inner| inner.into())
                } else {
                    self.generate_signed_batch_info(batch_info).ok()
                }
            },
            Err(e) => {
                debug!("QS: failed to store to cache {:?}", e);
                None
            },
        }
    }

    pub fn update_certified_timestamp(&self, certified_time: u64) {
        trace!("QS: batch reader updating time {:?}", certified_time);
        self.last_certified_time
            .fetch_max(certified_time, Ordering::SeqCst);

        let expired_keys = self.clear_expired_payload(certified_time);
        if let Err(e) = self.db.delete_batches(expired_keys.clone()) {
            debug!("Error deleting batches: {:?}", e)
        }
        if let Err(e) = self.db.delete_batches_v2(expired_keys) {
            debug!("Error deleting v2 batches: {:?}", e)
        }
    }

    fn last_certified_time(&self) -> u64 {
        self.last_certified_time.load(Ordering::Relaxed)
    }

    fn get_batch_from_db(
        &self,
        digest: &HashValue,
        is_v2: bool,
    ) -> ExecutorResult<PersistedValue<BatchInfoExt>> {
        counters::GET_BATCH_FROM_DB_COUNT.inc();

        if is_v2 {
            match self.db.get_batch_v2(digest) {
                Ok(Some(value)) => Ok(value),
                Ok(None) | Err(_) => {
                    warn!("Could not get batch from db");
                    Err(ExecutorError::CouldNotGetData)
                },
            }
        } else {
            match self.db.get_batch(digest) {
                Ok(Some(value)) => Ok(value.into()),
                Ok(None) | Err(_) => {
                    warn!("Could not get batch from db");
                    Err(ExecutorError::CouldNotGetData)
                },
            }
        }
    }

    pub(crate) fn get_batch_from_local(
        &self,
        digest: &HashValue,
    ) -> ExecutorResult<PersistedValue<BatchInfoExt>> {
        if let Some(value) = self.db_cache.get(digest) {
            if value.payload_storage_mode() == StorageMode::PersistedOnly {
                self.get_batch_from_db(digest, value.batch_info().is_v2())
            } else {
                // Available in memory.
                Ok(value.clone())
            }
        } else {
            Err(ExecutorError::CouldNotGetData)
        }
    }

    /// This calls lets the caller subscribe to a batch being added to the batch store.
    /// This can be useful in cases where there are multiple flows to add a batch (like
    /// direct from author batch / batch requester fetch) to the batch store and either
    /// flow needs to subscribe to the other.
    fn subscribe(&self, digest: HashValue) -> oneshot::Receiver<PersistedValue<BatchInfoExt>> {
        let (tx, rx) = oneshot::channel();
        self.persist_subscribers.entry(digest).or_default().push(tx);

        // This is to account for the race where this subscribe call happens after the
        // persist call.
        if let Ok(value) = self.get_batch_from_local(&digest) {
            self.notify_subscribers(value)
        }

        rx
    }

    fn notify_subscribers(&self, value: PersistedValue<BatchInfoExt>) {
        if let Some((_, subscribers)) = self.persist_subscribers.remove(value.digest()) {
            for subscriber in subscribers {
                subscriber.send(value.clone()).ok();
            }
        }
    }
}

impl BatchWriter for BatchStore {
    fn persist(
        &self,
        persist_requests: Vec<PersistedValue<BatchInfoExt>>,
    ) -> Vec<SignedBatchInfo<BatchInfoExt>> {
        let mut signed_infos = vec![];
        for persist_request in persist_requests.into_iter() {
            let batch_info = persist_request.batch_info().clone();
            if let Some(signed_info) = self.persist_inner(batch_info, persist_request.clone()) {
                self.notify_subscribers(persist_request);
                signed_infos.push(signed_info);
            }
        }
        signed_infos
    }
}

pub trait BatchReader: Send + Sync {
    fn get_batch_info(&self, digest: &HashValue) -> Option<BatchInfo>;

    fn get_batch(
        &self,
        batch_info: BatchInfo,
        signers: Vec<PeerId>,
    ) -> Shared<Pin<Box<dyn Future<Output = ExecutorResult<Vec<SignedTransaction>>> + Send>>>;

    fn update_certified_timestamp(&self, certified_time: u64);
}

struct BatchFetchUnit {
    proposals: HashSet<BatchInfo>,
    responders: Arc<Mutex<BTreeSet<PeerId>>>,
    fut: Shared<Pin<Box<dyn Future<Output = ExecutorResult<Vec<SignedTransaction>>> + Send>>>,
}

pub struct BatchReaderImpl<T> {
    batch_store: Arc<BatchStore>,
    batch_requester: Arc<BatchRequester<T>>,
    max_batch_txns: u64,
    max_batch_bytes: u64,
    max_batch_expiry_gap_usecs: u64,
    inflight_fetch_requests: Arc<Mutex<HashMap<HashValue, BatchFetchUnit>>>,
}

impl<T: QuorumStoreSender + Clone + Send + Sync + 'static> BatchReaderImpl<T> {
    pub(crate) fn new(
        batch_store: Arc<BatchStore>,
        batch_requester: BatchRequester<T>,
        config: &QuorumStoreConfig,
    ) -> Self {
        Self {
            batch_store,
            batch_requester: Arc::new(batch_requester),
            max_batch_txns: config.receiver_max_batch_txns as u64,
            max_batch_bytes: config.receiver_max_batch_bytes as u64,
            max_batch_expiry_gap_usecs: config.batch_expiry_gap_when_init_usecs,
            inflight_fetch_requests: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn get_or_fetch_batch(
        &self,
        batch_info: BatchInfo,
        responders: Vec<PeerId>,
    ) -> Shared<Pin<Box<dyn Future<Output = ExecutorResult<Vec<SignedTransaction>>> + Send>>> {
        let mut responders = responders.into_iter().collect();
        let batch_digest = *batch_info.digest();

        self.inflight_fetch_requests
            .lock()
            .entry(batch_digest)
            .and_modify(|fetch_unit| {
                fetch_unit.responders.lock().append(&mut responders);
                fetch_unit.proposals.insert(batch_info.clone());
            })
            .or_insert_with(|| {
                let responders = Arc::new(Mutex::new(responders));
                let responders_clone = responders.clone();

                let inflight_requests_clone = self.inflight_fetch_requests.clone();
                let batch_store = self.batch_store.clone();
                let requester = self.batch_requester.clone();

                let max_batch_txns = self.max_batch_txns;
                let max_batch_bytes = self.max_batch_bytes;
                let max_batch_expiry_gap_usecs = self.max_batch_expiry_gap_usecs;
                let requested_expiration = batch_info.expiration();

                let fut = async move {
                    if let Ok(mut value) = batch_store.get_batch_from_local(&batch_digest) {
                        inflight_requests_clone.lock().remove(&batch_digest);
                        return Ok(value.take_payload().expect("Must have payload"));
                    }

                    counters::MISSED_BATCHES_COUNT.inc();
                    let subscriber_rx = batch_store.subscribe(batch_digest);
                    let result = requester
                        .request_batch(
                            batch_digest,
                            requested_expiration,
                            responders,
                            subscriber_rx,
                            |certified_time| {
                                // Check all joined proposals and close the failed fetch under
                                // the same lock that registers new callers.
                                let mut inflight = inflight_requests_clone.lock();
                                let fetch = inflight
                                    .get(&batch_digest)
                                    .expect("Batch fetch must be registered");
                                if certified_time.is_some_and(|timestamp| {
                                    fetch.proposals.iter().any(|p| p.expiration() >= timestamp)
                                }) {
                                    return false;
                                }
                                inflight.remove(&batch_digest);
                                true
                            },
                        )
                        .await;
                    batch_store.persist_subscribers.remove_if_mut(
                        &batch_digest,
                        |_, subscribers| {
                            subscribers.retain(|subscriber| !subscriber.is_closed());
                            subscribers.is_empty()
                        },
                    );

                    let mut value = result?;
                    let expiration = {
                        let mut inflight = inflight_requests_clone.lock();
                        let fetch = inflight
                            .get(&batch_digest)
                            .expect("Batch fetch must be registered");
                        let expiration = if verify_batch_info_limits(
                            value.batch_info(),
                            max_batch_txns,
                            max_batch_bytes,
                        )
                        .is_ok()
                        {
                            fetch
                                .proposals
                                .iter()
                                .filter(|proposal| {
                                    proposal.epoch() == batch_store.epoch()
                                        && ensure_batch_metadata(*proposal, value.batch_info())
                                            .is_ok()
                                })
                                .map(TBatchInfo::expiration)
                                .max()
                        } else {
                            None
                        };
                        if expiration.is_none() {
                            // A later caller can start a new fetch with a matching proposal.
                            inflight.remove(&batch_digest);
                        }
                        expiration
                    };

                    if let Some(expiration) = expiration {
                        // Storage checks expiration against certified time, which can be
                        // ahead of the local clock.
                        let retention_base = batch_store
                            .last_certified_time()
                            .max(duration_since_epoch().as_micros() as u64);
                        let max_expiration =
                            retention_base.saturating_add(max_batch_expiry_gap_usecs);
                        batch_store.persist(vec![value
                            .clone()
                            .with_retention(batch_store.epoch(), expiration.min(max_expiration))]);
                        inflight_requests_clone.lock().remove(&batch_digest);
                    }
                    // An ordered block can use the digest-verified payload even if storage
                    // admission failed. Voting also requires the batch to be available locally.
                    Ok(value
                        .take_payload()
                        .expect("Fetched batch must have payload"))
                }
                .boxed()
                .shared();

                tokio::spawn(fut.clone());

                BatchFetchUnit {
                    proposals: HashSet::from([batch_info.clone()]),
                    responders: responders_clone,
                    fut,
                }
            })
            .fut
            .clone()
    }
}

impl<T: QuorumStoreSender + Clone + Send + Sync + 'static> BatchReader for BatchReaderImpl<T> {
    fn get_batch_info(&self, digest: &HashValue) -> Option<BatchInfo> {
        self.batch_store
            .get_batch_from_local(digest)
            .map(|value| value.batch_info().info().clone())
            .ok()
    }

    fn get_batch(
        &self,
        batch_info: BatchInfo,
        responders: Vec<PeerId>,
    ) -> Shared<Pin<Box<dyn Future<Output = ExecutorResult<Vec<SignedTransaction>>> + Send>>> {
        self.get_or_fetch_batch(batch_info, responders)
    }

    fn update_certified_timestamp(&self, certified_time: u64) {
        self.batch_store.update_certified_timestamp(certified_time);
    }
}

pub trait BatchWriter: Send + Sync {
    fn persist(
        &self,
        persist_requests: Vec<PersistedValue<BatchInfoExt>>,
    ) -> Vec<SignedBatchInfo<BatchInfoExt>>;
}
