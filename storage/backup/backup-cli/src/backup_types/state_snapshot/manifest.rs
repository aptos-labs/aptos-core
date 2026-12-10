// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::storage::FileHandle;
use aptos_crypto::HashValue;
use aptos_types::transaction::Version;
use serde::{Deserialize, Serialize};

/// A chunk of a state snapshot manifest, representing accounts in the key range
/// [`first_key`, `last_key`] (right side inclusive).
#[derive(Deserialize, Serialize)]
pub struct StateSnapshotChunk {
    /// index of the first account in this chunk over all accounts.
    pub first_idx: usize,
    /// index of the last account in this chunk over all accounts.
    pub last_idx: usize,
    /// key of the first account in this chunk.
    pub first_key: HashValue,
    /// key of the last account in this chunk.
    pub last_key: HashValue,
    /// Repeated `len(record) + record` where `record` is BCS serialized tuple
    /// `(key, state_value)`
    pub blobs: FileHandle,
    /// BCS serialized `SparseMerkleRangeProof` that proves this chunk adds up to the root hash
    /// indicated in the backup (`StateSnapshotBackup::root_hash`).
    pub proof: FileHandle,
}

/// State snapshot backup manifest, representing a complete state view at specified version.
#[derive(Deserialize, Serialize)]
pub struct StateSnapshotBackup {
    /// Version at which this state snapshot is taken.
    pub version: Version,
    /// Epoch in which this state snapshot is taken.
    pub epoch: u64,
    /// Hash of the state tree root.
    pub root_hash: HashValue,
    /// All account blobs in chunks.
    pub chunks: Vec<StateSnapshotChunk>,
    /// BCS serialized
    /// `Tuple(TransactionInfoWithProof, LedgerInfoWithSignatures)`.
    ///   - The `TransactionInfoWithProof` is at `Version` above, and carries the same `root_hash`
    /// above; It proves that at specified version the root hash is as specified in a chain
    /// represented by the LedgerInfo below.
    ///   - The signatures on the `LedgerInfoWithSignatures` has a version greater than or equal to
    /// the version of this backup but is within the same epoch, so the signatures on it can be
    /// verified by the validator set in the same epoch, which can be provided by an
    /// `EpochStateBackup` recovered prior to this to the DB; Requiring it to be in the same epoch
    /// limits the requirement on such `EpochStateBackup` to no older than the same epoch.
    pub proof: FileHandle,
    /// Native-position state at the same version, present when the transaction info at
    /// `version` commits a position state root. Proved by the same `proof` above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub positions: Option<NativeSnapshotBackup>,
    /// Native-order state at the same version, present when the transaction info at
    /// `version` commits an order state root. Proved by the same `proof` above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orders: Option<NativeSnapshotBackup>,
    /// Native-collateral state at the same version, present when the transaction info at
    /// `version` commits a collateral state root. Proved by the same `proof` above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collateral: Option<NativeSnapshotBackup>,
    /// Hot state at the same version, present when the transaction info at `version` commits a
    /// hot state root. Proved by the same `proof` above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot_state: Option<HotStateSnapshotBackup>,
}

/// A native store's section of a state snapshot backup.
#[derive(Deserialize, Serialize)]
pub struct NativeSnapshotBackup {
    /// Hash of the store's tree root, as committed by the transaction info at the
    /// snapshot's version.
    pub root_hash: HashValue,
    /// All entries in chunks; empty for the empty tree.
    pub chunks: Vec<StateSnapshotChunk>,
}

/// The hot state section of a state snapshot backup.
#[derive(Deserialize, Serialize)]
pub struct HotStateSnapshotBackup {
    /// Hash of the hot state tree root, as committed by the transaction info at the
    /// snapshot's version.
    pub root_hash: HashValue,
    /// All entries in chunks; empty for the empty tree. Records are
    /// `(StateKey, HotStateValue)`.
    pub chunks: Vec<StateSnapshotChunk>,
}

/// Which tree a snapshot chunk belongs to; selects the backup service endpoints.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotKind {
    State,
    Position,
    Order,
    Collateral,
    HotState,
}

#[derive(Clone, Copy)]
pub(crate) enum SnapshotEndpoint {
    ItemCount,
    Chunk,
    RangeProof,
}

impl SnapshotKind {
    pub(crate) fn endpoint(self, endpoint: SnapshotEndpoint) -> &'static str {
        match (self, endpoint) {
            (Self::State, SnapshotEndpoint::ItemCount) => "state_item_count",
            (Self::State, SnapshotEndpoint::Chunk) => "state_snapshot_chunk",
            (Self::State, SnapshotEndpoint::RangeProof) => "state_range_proof",
            (Self::Position, SnapshotEndpoint::ItemCount) => "position_state_item_count",
            (Self::Position, SnapshotEndpoint::Chunk) => "position_state_snapshot_chunk",
            (Self::Position, SnapshotEndpoint::RangeProof) => "position_state_range_proof",
            (Self::Order, SnapshotEndpoint::ItemCount) => "order_state_item_count",
            (Self::Order, SnapshotEndpoint::Chunk) => "order_state_snapshot_chunk",
            (Self::Order, SnapshotEndpoint::RangeProof) => "order_state_range_proof",
            (Self::Collateral, SnapshotEndpoint::ItemCount) => "collateral_state_item_count",
            (Self::Collateral, SnapshotEndpoint::Chunk) => "collateral_state_snapshot_chunk",
            (Self::Collateral, SnapshotEndpoint::RangeProof) => "collateral_state_range_proof",
            (Self::HotState, SnapshotEndpoint::ItemCount) => "hot_state_item_count",
            (Self::HotState, SnapshotEndpoint::Chunk) => "hot_state_snapshot_chunk",
            (Self::HotState, SnapshotEndpoint::RangeProof) => "hot_state_range_proof",
        }
    }

    /// Names the tree in logs and errors.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Position => "position",
            Self::Order => "order",
            Self::Collateral => "collateral",
            Self::HotState => "hot",
        }
    }
}
