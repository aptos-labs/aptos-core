// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use anyhow::ensure;
use aptos_consensus_types::{
    common::{BatchPayload, TxnSummaryWithExpiration},
    proof_of_store::{BatchInfo, BatchInfoExt, BatchKind, TBatchInfo},
};
use aptos_crypto::{hash::CryptoHash, HashValue};
use aptos_types::{
    ledger_info::LedgerInfoWithSignatures, quorum_store::BatchId, transaction::SignedTransaction,
    validator_verifier::ValidatorVerifier, PeerId,
};
use serde::{Deserialize, Serialize};
use serde_name::{DeserializeNameAdapter, SerializeNameAdapter};
use std::{
    fmt::{Display, Formatter},
    ops::Deref,
};

pub(crate) fn ensure_batch_metadata(
    expected: &impl TBatchInfo,
    actual: &impl TBatchInfo,
) -> anyhow::Result<()> {
    ensure!(
        expected.author() == actual.author(),
        "Batch {} claims author {}, but the batch author is {}",
        expected.digest(),
        expected.author(),
        actual.author(),
    );
    ensure!(
        expected.num_txns() == actual.num_txns() && expected.num_bytes() == actual.num_bytes(),
        "Batch {} claims {} transactions and {} bytes, but the batch has {} transactions and {} bytes",
        expected.digest(),
        expected.num_txns(),
        expected.num_bytes(),
        actual.num_txns(),
        actual.num_bytes(),
    );
    Ok(())
}

#[derive(Clone, Eq, Deserialize, Serialize, PartialEq, Debug)]
pub struct PersistedValue<T> {
    info: T,
    maybe_payload: Option<Vec<SignedTransaction>>,
}

#[derive(PartialEq, Debug)]
pub(crate) enum StorageMode {
    PersistedOnly,
    MemoryAndPersisted,
}

impl<T: TBatchInfo> PersistedValue<T> {
    pub(crate) fn new(info: T, maybe_payload: Option<Vec<SignedTransaction>>) -> Self {
        Self {
            info,
            maybe_payload,
        }
    }

    pub(crate) fn payload_storage_mode(&self) -> StorageMode {
        match self.maybe_payload {
            Some(_) => StorageMode::MemoryAndPersisted,
            None => StorageMode::PersistedOnly,
        }
    }

    pub(crate) fn take_payload(&mut self) -> Option<Vec<SignedTransaction>> {
        self.maybe_payload.take()
    }

    #[allow(dead_code)]
    pub(crate) fn remove_payload(&mut self) {
        self.maybe_payload = None;
    }

    pub fn batch_info(&self) -> &T {
        &self.info
    }

    pub fn payload(&self) -> &Option<Vec<SignedTransaction>> {
        &self.maybe_payload
    }

    pub fn summary(&self) -> Vec<TxnSummaryWithExpiration> {
        if let Some(payload) = &self.maybe_payload {
            return payload
                .iter()
                .map(|txn| {
                    TxnSummaryWithExpiration::new(
                        txn.sender(),
                        txn.replay_protector(),
                        txn.expiration_timestamp_secs(),
                        txn.committed_hash(),
                    )
                })
                .collect();
        }
        vec![]
    }

    pub fn unpack(self) -> (T, Option<Vec<SignedTransaction>>) {
        (self.info, self.maybe_payload)
    }
}

impl PersistedValue<BatchInfoExt> {
    pub(super) fn with_proposal_retention(mut self, proposal_info: &BatchInfo) -> Self {
        // Epoch and expiration are local retention inputs. The response supplies the
        // metadata that is checked against the transactions when the batch is served.
        let info = BatchInfo::new(
            self.author(),
            self.batch_id(),
            proposal_info.epoch(),
            proposal_info.expiration(),
            *self.digest(),
            self.num_txns(),
            self.num_bytes(),
            self.gas_bucket_start(),
        );
        match &mut self.info {
            BatchInfoExt::V1 { info: stored } | BatchInfoExt::V2 { info: stored, .. } => {
                *stored = info;
            },
        }
        self
    }
}

impl<T: TBatchInfo> Deref for PersistedValue<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.info
    }
}

impl<T: TBatchInfo> TryFrom<PersistedValue<T>> for Batch<T> {
    type Error = anyhow::Error;

    fn try_from(value: PersistedValue<T>) -> Result<Self, Self::Error> {
        let author = value.author();
        Ok(Batch {
            batch_info: value.info,
            payload: BatchPayload::new(
                author,
                value
                    .maybe_payload
                    .ok_or_else(|| anyhow::anyhow!("Payload not exist"))?,
            ),
        })
    }
}

impl From<PersistedValue<BatchInfo>> for PersistedValue<BatchInfoExt> {
    fn from(value: PersistedValue<BatchInfo>) -> Self {
        let (batch_info, payload) = value.unpack();
        PersistedValue::new(batch_info.into(), payload)
    }
}

impl TryFrom<PersistedValue<BatchInfoExt>> for PersistedValue<BatchInfo> {
    type Error = anyhow::Error;

    fn try_from(value: PersistedValue<BatchInfoExt>) -> Result<Self, Self::Error> {
        let (batch_info, payload) = value.unpack();
        ensure!(!batch_info.is_v2(), "Expected Batch Info V1");
        Ok(PersistedValue::new(batch_info.unpack_info(), payload))
    }
}

#[cfg(test)]
mod tests {
    use aptos_config::config;

    #[test]
    fn test_batch_payload_padding() {
        use super::*;
        let empty_batch_payload = BatchPayload::new(PeerId::random(), vec![]);
        // We overestimate the ULEB128 encoding of the number of transactions as 128 bytes.
        assert_eq!(
            empty_batch_payload.num_bytes() + 127,
            config::BATCH_PADDING_BYTES
        );
    }

    #[test]
    fn verify_v2_rejects_v1_batch_in_batch_msg_v2() {
        use super::*;
        use aptos_consensus_types::proof_of_store::BatchKind;
        use aptos_types::quorum_store::BatchId;

        let author = PeerId::random();
        let v1 = Batch::<BatchInfoExt>::new_v1(BatchId::new_for_test(1), vec![], 1, 1, author, 0);
        let v2 = Batch::<BatchInfoExt>::new_v2(
            BatchId::new_for_test(2),
            vec![],
            1,
            u64::MAX,
            author,
            0,
            BatchKind::Normal,
        );
        // Mirrors the disclosed crafted message: V1 first, V2 second.
        let msg = BatchMsg::new(vec![v1, v2]);
        let err = msg
            .verify_v2(author, 10, &ValidatorVerifier::new(vec![]))
            .expect_err("must reject V1 entry in BatchMsgV2");
        assert!(
            err.to_string().contains("Non-V2 batch in BatchMsgV2"),
            "unexpected error: {err}"
        );
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(remote = "Batch")]
pub struct Batch<T: TBatchInfo> {
    batch_info: T,
    payload: BatchPayload,
}

impl<'de, T> Deserialize<'de> for Batch<T>
where
    T: Deserialize<'de> + TBatchInfo,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::de::Deserializer<'de>,
    {
        Batch::deserialize(DeserializeNameAdapter::new(
            deserializer,
            std::any::type_name::<Self>(),
        ))
    }
}

impl<T> Serialize for Batch<T>
where
    T: Serialize + TBatchInfo,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::ser::Serializer,
    {
        Batch::serialize(
            self,
            SerializeNameAdapter::new(serializer, std::any::type_name::<Self>()),
        )
    }
}

impl Batch<BatchInfo> {
    pub fn new(
        batch_id: BatchId,
        payload: Vec<SignedTransaction>,
        epoch: u64,
        expiration: u64,
        batch_author: PeerId,
        gas_bucket_start: u64,
    ) -> Self {
        let payload = BatchPayload::new(batch_author, payload);
        let batch_info = BatchInfo::new(
            batch_author,
            batch_id,
            epoch,
            expiration,
            payload.hash(),
            payload.num_txns() as u64,
            payload.num_bytes() as u64,
            gas_bucket_start,
        );
        Self::new_generic(batch_info, payload)
    }
}

impl Batch<BatchInfoExt> {
    pub fn new_v2(
        batch_id: BatchId,
        payload: Vec<SignedTransaction>,
        epoch: u64,
        expiration: u64,
        batch_author: PeerId,
        gas_bucket_start: u64,
        batch_kind: BatchKind,
    ) -> Self {
        let payload = BatchPayload::new(batch_author, payload);
        let batch_info = BatchInfoExt::new_v2(
            batch_author,
            batch_id,
            epoch,
            expiration,
            payload.hash(),
            payload.num_txns() as u64,
            payload.num_bytes() as u64,
            gas_bucket_start,
            batch_kind,
        );
        Self::new_generic(batch_info, payload)
    }

    pub fn new_v1(
        batch_id: BatchId,
        payload: Vec<SignedTransaction>,
        epoch: u64,
        expiration: u64,
        batch_author: PeerId,
        gas_bucket_start: u64,
    ) -> Self {
        let payload = BatchPayload::new(batch_author, payload);
        let batch_info = BatchInfoExt::new_v1(
            batch_author,
            batch_id,
            epoch,
            expiration,
            payload.hash(),
            payload.num_txns() as u64,
            payload.num_bytes() as u64,
            gas_bucket_start,
        );
        Self::new_generic(batch_info, payload)
    }
}

impl<T: TBatchInfo> Batch<T> {
    pub fn new_generic(batch_info: T, payload: BatchPayload) -> Self {
        Self {
            batch_info,
            payload,
        }
    }

    pub fn verify(&self) -> anyhow::Result<()> {
        ensure!(
            self.payload.author() == self.author(),
            "Payload author doesn't match the info"
        );
        ensure!(
            self.payload.hash() == *self.digest(),
            "Payload hash doesn't match the digest"
        );
        ensure!(
            self.payload.num_txns() >= 1,
            "Batch must contain at least one transaction, got 0",
        );
        ensure!(
            self.payload.num_txns() as u64 == self.num_txns(),
            "Payload num txns doesn't match batch info"
        );
        ensure!(
            self.payload.num_bytes() as u64 == self.num_bytes(),
            "Payload num bytes doesn't match batch info"
        );
        for txn in self.payload.txns() {
            ensure!(
                txn.gas_unit_price() >= self.gas_bucket_start(),
                "Payload gas unit price doesn't match batch info"
            );
        }

        aptos_consensus_types::common::verify_batch_kind_transactions(
            self.batch_info.batch_kind(),
            self.payload.txns(),
        )?;

        Ok(())
    }

    /// Verify the batch, and that it matches the requested digest
    pub fn verify_with_digest(&self, requested_digest: HashValue) -> anyhow::Result<()> {
        ensure!(
            requested_digest == *self.digest(),
            "Response digest doesn't match the request"
        );
        self.verify()?;
        Ok(())
    }

    pub fn into_transactions(self) -> Vec<SignedTransaction> {
        self.payload.into_transactions()
    }

    pub fn txns(&self) -> &[SignedTransaction] {
        self.payload.txns()
    }

    pub fn batch_info(&self) -> &T {
        &self.batch_info
    }
}

impl<T: TBatchInfo> Deref for Batch<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.batch_info
    }
}

impl From<Batch<BatchInfo>> for Batch<BatchInfoExt> {
    fn from(batch: Batch<BatchInfo>) -> Self {
        let Batch {
            batch_info,
            payload,
        } = batch;
        Self {
            batch_info: batch_info.into(),
            payload,
        }
    }
}

impl TryFrom<Batch<BatchInfoExt>> for Batch<BatchInfo> {
    type Error = anyhow::Error;

    fn try_from(batch: Batch<BatchInfoExt>) -> Result<Self, Self::Error> {
        ensure!(
            matches!(batch.batch_info(), &BatchInfoExt::V1 { .. }),
            "Batch must be V1 type"
        );
        let Batch {
            batch_info,
            payload,
        } = batch;
        Ok(Self {
            batch_info: batch_info.unpack_info(),
            payload,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct BatchRequest {
    epoch: u64,
    source: PeerId,
    digest: HashValue,
}

impl Display for BatchRequest {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "BatchRequest: epoch: {}, source: {}, digest {}",
            self.epoch, self.source, self.digest
        )
    }
}

impl BatchRequest {
    pub fn new(source: PeerId, epoch: u64, digest: HashValue) -> Self {
        Self {
            epoch,
            source,
            digest,
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn verify(&self, peer_id: PeerId) -> anyhow::Result<()> {
        if self.source == peer_id {
            Ok(())
        } else {
            Err(anyhow::anyhow!(
                "Sender mismatch: peer_id: {}, source: {}",
                self.source,
                peer_id
            ))
        }
    }

    pub fn source(&self) -> PeerId {
        self.source
    }

    pub fn digest(&self) -> HashValue {
        self.digest
    }
}

impl<T: TBatchInfo> From<Batch<T>> for PersistedValue<T> {
    fn from(value: Batch<T>) -> Self {
        let Batch {
            batch_info,
            payload,
        } = value;
        PersistedValue::new(batch_info, Some(payload.into_transactions()))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub enum BatchResponse {
    Batch(Batch<BatchInfo>),
    NotFound(LedgerInfoWithSignatures),
    BatchV2(Batch<BatchInfoExt>),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BatchMsg<T: TBatchInfo> {
    batches: Vec<Batch<T>>,
}

impl<T: TBatchInfo> BatchMsg<T> {
    pub fn new(batches: Vec<Batch<T>>) -> Self {
        Self { batches }
    }

    /// Per-batch verification shared by V1 (`verify`) and V2 (`verify_v2`).
    /// Variant-specific gating is layered on by the concrete impls.
    fn verify_inner(
        &self,
        peer_id: PeerId,
        max_num_batches: usize,
        verifier: &ValidatorVerifier,
    ) -> anyhow::Result<()> {
        ensure!(!self.batches.is_empty(), "Empty message");
        ensure!(
            self.batches.len() <= max_num_batches,
            "Too many batches: {} > {}",
            self.batches.len(),
            max_num_batches
        );
        let epoch_authors = verifier.address_to_validator_index();
        for batch in self.batches.iter() {
            ensure!(
                epoch_authors.contains_key(&batch.author()),
                "Invalid author {} for batch {} in current epoch",
                batch.author(),
                batch.digest()
            );
            ensure!(
                batch.author() == peer_id,
                "Batch author doesn't match sender"
            );
            batch.verify()?
        }
        Ok(())
    }

    pub fn has_encrypted_batches(&self) -> bool {
        self.batches
            .iter()
            .any(|b| b.batch_info().batch_kind() == Some(BatchKind::Encrypted))
    }

    pub fn epoch(&self) -> anyhow::Result<u64> {
        ensure!(!self.batches.is_empty(), "Empty message");
        let epoch = self.batches[0].epoch();
        for batch in self.batches.iter() {
            ensure!(
                batch.epoch() == epoch,
                "Epoch mismatch: {} != {}",
                batch.epoch(),
                epoch
            );
        }
        Ok(epoch)
    }

    pub fn author(&self) -> Option<PeerId> {
        self.batches.first().map(|batch| batch.author())
    }

    pub fn take(self) -> Vec<Batch<T>> {
        self.batches
    }
}

impl BatchMsg<BatchInfo> {
    pub fn verify(
        &self,
        peer_id: PeerId,
        max_num_batches: usize,
        verifier: &ValidatorVerifier,
    ) -> anyhow::Result<()> {
        self.verify_inner(peer_id, max_num_batches, verifier)
    }
}

impl BatchMsg<BatchInfoExt> {
    pub fn verify_v2(
        &self,
        peer_id: PeerId,
        max_num_batches: usize,
        verifier: &ValidatorVerifier,
    ) -> anyhow::Result<()> {
        for batch in self.batches.iter() {
            ensure!(batch.batch_info().is_v2(), "Non-V2 batch in BatchMsgV2");
        }
        self.verify_inner(peer_id, max_num_batches, verifier)
    }
}

impl From<BatchMsg<BatchInfo>> for BatchMsg<BatchInfoExt> {
    fn from(msg: BatchMsg<BatchInfo>) -> Self {
        Self {
            batches: msg.batches.into_iter().map(|b| b.into()).collect(),
        }
    }
}
