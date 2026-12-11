// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    code_cache_global::GlobalModuleCache,
    types::InputOutputKey,
    view::{GroupReadResult, LatestView, ReadResult},
};
use anyhow::bail;
use aptos_aggregator::{
    delta_math::DeltaHistory,
    types::{DelayedFieldValue, DelayedFieldsSpeculativeError, ReadPosition},
};
use aptos_mvhashmap::{
    types::{
        FastHashMap, FastHashSet, Incarnation, MVDataError, MVDataOutput, MVDelayedFieldsError,
        MVGroupError, StorageVersion, TxnIndex, Version,
    },
    versioned_data::VersionedData,
    versioned_delayed_fields::TVersionedDelayedFieldView,
    versioned_group_data::VersionedGroupData,
};
use aptos_types::{
    block_executor::value::{SpeculativeValue, ValueWithLayout},
    error::{code_invariant_error, PanicError, PanicOr},
    executable::ModulePath,
    state_store::{state_value::StateValueMetadata, TStateView},
    transaction::BlockExecutableTransaction as Transaction,
    vm::modules::AptosModuleExtension,
    vm_status::StatusCode,
    write_set::TransactionWrite,
};
use aptos_vm_types::resolver::ResourceGroupSize;
use bytes::Bytes;
use derivative::Derivative;
use hashbrown::Equivalent;
use move_binary_format::{
    errors::{Location, PartialVMError, PartialVMResult, VMResult},
    CompiledModule,
};
use move_core_types::{
    account_address::AccountAddress, identifier::IdentStr, language_storage::ModuleId,
    value::MoveTypeLayout,
};
use move_vm_runtime::{
    Module, ModuleStorage, NoOpLayoutCache, RuntimeEnvironment, WithRuntimeEnvironment,
};
use move_vm_types::{
    code::{ModuleCode, SyncModuleCache, WithAddress, WithBytes, WithHash, WithName, WithSize},
    delayed_values::delayed_field_id::DelayedFieldID,
};
use serde::Serialize;
use std::{
    collections::{
        hash_map::Entry::{self, Occupied, Vacant},
        BTreeMap, BTreeSet, HashMap, HashSet,
    },
    fmt::Debug,
    hash::Hash,
    ops::Deref,
    sync::Arc,
};
use triomphe::Arc as TriompheArc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadKind {
    Exists,
    Metadata,
    ResourceSize,
    MetadataAndResourceSize,
    Value,
}

/// The enum captures the state that the transaction execution extracted from
/// a read callback to block executor, in order to be validated by Block-STM.
/// The captured state is fine-grained, e.g. it distinguishes between reading
/// a full value, and other kinds of reads that may access only the metadata
/// information, or check whether data exists at a given key.
#[derive(Derivative)]
#[derivative(Clone(bound = ""), Debug(bound = ""), PartialEq(bound = ""))]
pub(crate) enum DataRead<V> {
    // Version supersedes V comparison.
    Versioned(
        Version,
        // Currently, we are conservative and check the version for equality
        // (version implies value equality, but not vice versa). TODO: when
        // comparing the instances of V is cheaper, compare those instead.
        #[derivative(PartialEq = "ignore", Debug = "ignore")] TriompheArc<V>,
        #[derivative(PartialEq = "ignore", Debug = "ignore")] Option<TriompheArc<MoveTypeLayout>>,
    ),
    // Metadata and ResourceSize are insufficient to determine each other, but both
    // can be determined from Versioned. When both are available, the information
    // is stored in the MetadataAndResourceSize variant.
    MetadataAndResourceSize(Option<StateValueMetadata>, Option<u64>),
    Metadata(Option<StateValueMetadata>),
    ResourceSize(Option<u64>),
    // Exists is a lower tier, can be determined both from Metadata and ResourceSize.
    Exists(bool),
    // CAUTION: when adding a new variant here, it must be ensured that compare
    // data reads implements a comparison (o.w. unreachable arm will be hit).
}

impl<V> DataRead<V> {
    // Assigns highest rank to Versioned, then Metadata, then Exists.
    // (e.g. versioned read implies metadata and existence information, and
    // metadata information implies existence information).
    fn get_kind(&self) -> ReadKind {
        use DataRead::*;
        match self {
            Versioned(_, _, _) => ReadKind::Value,
            MetadataAndResourceSize(_, _) => ReadKind::MetadataAndResourceSize,
            Metadata(_) => ReadKind::Metadata,
            ResourceSize(_) => ReadKind::ResourceSize,
            Exists(_) => ReadKind::Exists,
        }
    }
}

impl<V: TransactionWrite> DataRead<V> {
    fn merge_metadata_and_size(&mut self, other: &DataRead<V>) -> bool {
        if let DataRead::ResourceSize(size) = other {
            if let DataRead::Metadata(metadata) = self {
                *self = DataRead::MetadataAndResourceSize(std::mem::take(metadata), *size);
                return true;
            }
        }
        if let DataRead::Metadata(metadata) = other {
            if let DataRead::ResourceSize(size) = self {
                *self = DataRead::MetadataAndResourceSize(metadata.clone(), std::mem::take(size));
                return true;
            }
        }
        false
    }

    fn value_size(v: &TriompheArc<V>) -> Option<u64> {
        v.bytes().map(|bytes| bytes.len() as u64)
    }

    /// Convert to a different kind of DataRead.
    ///
    /// If the reads contains sufficient information, extract this information and generate
    /// a new DataRead of the desired kind (e.g. Metadata kind from Value).
    ///
    /// Note that metadata or size do not contain sufficient information to determine
    /// MetadataAndResourceSize variant, but it is possible to convert in the other direction.
    pub(crate) fn convert_to(&self, kind: &ReadKind) -> Option<DataRead<V>> {
        match self {
            DataRead::Versioned(version, v, layout) => {
                Self::versioned_convert_to(version, v, layout, kind)
            },
            DataRead::MetadataAndResourceSize(metadata, size) => {
                Self::metadata_and_size_convert_to(metadata, *size, kind)
            },
            DataRead::Metadata(metadata) => Self::metadata_convert_to(metadata, kind),
            DataRead::ResourceSize(size) => Self::resource_size_convert_to(*size, kind),
            DataRead::Exists(exists) => Self::exists_convert_to(*exists, kind),
        }
    }

    fn versioned_convert_to(
        version: &Version,
        v: &TriompheArc<V>,
        layout: &Option<TriompheArc<MoveTypeLayout>>,
        kind: &ReadKind,
    ) -> Option<DataRead<V>> {
        match kind {
            ReadKind::Value => Some(DataRead::Versioned(
                version.clone(),
                v.clone(),
                layout.clone(),
            )),
            ReadKind::MetadataAndResourceSize => Some(DataRead::MetadataAndResourceSize(
                v.as_state_value_metadata(),
                Self::value_size(v),
            )),
            ReadKind::Metadata => Some(DataRead::Metadata(v.as_state_value_metadata())),
            ReadKind::ResourceSize => Some(DataRead::ResourceSize(Self::value_size(v))),
            ReadKind::Exists => Some(DataRead::Exists(!v.is_deletion())),
        }
    }

    fn metadata_and_size_convert_to(
        maybe_metadata: &Option<StateValueMetadata>,
        maybe_size: Option<u64>,
        kind: &ReadKind,
    ) -> Option<DataRead<V>> {
        match kind {
            ReadKind::Value => None,
            ReadKind::MetadataAndResourceSize => Some(DataRead::MetadataAndResourceSize(
                maybe_metadata.clone(),
                maybe_size,
            )),
            ReadKind::Metadata => Some(DataRead::Metadata(maybe_metadata.clone())),
            ReadKind::ResourceSize => Some(DataRead::ResourceSize(maybe_size)),
            ReadKind::Exists => Some(DataRead::Exists(maybe_metadata.is_some())),
        }
    }

    fn metadata_convert_to(
        maybe_metadata: &Option<StateValueMetadata>,
        kind: &ReadKind,
    ) -> Option<DataRead<V>> {
        match kind {
            ReadKind::Value | ReadKind::MetadataAndResourceSize | ReadKind::ResourceSize => None,
            ReadKind::Metadata => Some(DataRead::Metadata(maybe_metadata.clone())),
            ReadKind::Exists => Some(DataRead::Exists(maybe_metadata.is_some())),
        }
    }

    fn resource_size_convert_to(maybe_size: Option<u64>, kind: &ReadKind) -> Option<DataRead<V>> {
        match kind {
            ReadKind::Value | ReadKind::MetadataAndResourceSize | ReadKind::Metadata => None,
            ReadKind::ResourceSize => Some(DataRead::ResourceSize(maybe_size)),
            ReadKind::Exists => Some(DataRead::Exists(maybe_size.is_some())),
        }
    }

    fn exists_convert_to(exists: bool, kind: &ReadKind) -> Option<DataRead<V>> {
        match kind {
            ReadKind::Value
            | ReadKind::MetadataAndResourceSize
            | ReadKind::Metadata
            | ReadKind::ResourceSize => None,
            ReadKind::Exists => Some(DataRead::Exists(exists)),
        }
    }

    pub(crate) fn from_value_with_layout(version: Version, value: ValueWithLayout<V>) -> Self {
        match value {
            // If value was never exchanged, then value shouldn't be used, and so we construct
            // a MetadataAndResourceSize variant that implies everything non-value. This also
            // ensures that RawFromStorage can't be consistent with any other value read.
            ValueWithLayout::RawFromStorage(v) => {
                DataRead::MetadataAndResourceSize(v.as_state_value_metadata(), Self::value_size(&v))
            },
            ValueWithLayout::Exchanged(v, layout) => {
                DataRead::Versioned(version, v.clone(), layout)
            },
        }
    }
}

// Represents the result of comparing DataReads ('self' and 'other').
#[derive(Debug)]
enum DataReadComparison {
    // Information in 'self' DataRead contains information about the kind of the
    // 'other' DataRead, and is consistent with 'other'.
    Contains,
    // Information in 'self' DataRead contains information about the kind of the
    // 'other' DataRead, but is inconsistent with 'other'.
    Inconsistent,
    // All information about the kind of 'other' is not contained in 'self' kind.
    // For example, exists does not provide enough information about metadata.
    Insufficient,
}

struct DataReadComparator {
    // If set, BlockSTM V2 is enabled.
    blockstm_v2_incarnation: Option<Incarnation>,
}

impl DataReadComparator {
    fn new(blockstm_v2_incarnation: Option<Incarnation>) -> Self {
        Self {
            blockstm_v2_incarnation,
        }
    }

    fn data_read_equals<V: PartialEq>(&self, v1: &DataRead<V>, v2: &DataRead<V>) -> bool {
        match (v1, v2) {
            (
                DataRead::Versioned(v1_version, v1_value, v1_layout),
                DataRead::Versioned(v2_version, v2_value, v2_layout),
            ) => {
                if v1_version == v2_version {
                    true
                } else {
                    // TODO(BlockSTMv2): Like in MVDataMap, we assume data reads are not equal if both layouts
                    // are set, in order to avoid expensive equality checks. This should be compensated here
                    // by the above early return if versions are equal (for both V1 and V2 BlockSTM).
                    self.blockstm_v2_incarnation.is_some()
                        && v1_layout.is_none()
                        && v2_layout.is_none()
                        && v1_value == v2_value
                }
            },
            (DataRead::Metadata(v1_metadata), DataRead::Metadata(v2_metadata)) => {
                v1_metadata == v2_metadata
            },
            (DataRead::Exists(v1_exists), DataRead::Exists(v2_exists)) => v1_exists == v2_exists,
            (
                DataRead::MetadataAndResourceSize(v1_metadata, v1_size),
                DataRead::MetadataAndResourceSize(v2_metadata, v2_size),
            ) => v1_metadata == v2_metadata && v1_size == v2_size,
            (DataRead::ResourceSize(v1_size), DataRead::ResourceSize(v2_size)) => {
                v1_size == v2_size
            },
            (
                DataRead::Versioned(_, _, _),
                DataRead::MetadataAndResourceSize(_, _)
                | DataRead::Metadata(_)
                | DataRead::ResourceSize(_)
                | DataRead::Exists(_),
            )
            | (
                DataRead::MetadataAndResourceSize(_, _),
                DataRead::Versioned(_, _, _)
                | DataRead::Metadata(_)
                | DataRead::ResourceSize(_)
                | DataRead::Exists(_),
            )
            | (
                DataRead::Metadata(_),
                DataRead::Versioned(_, _, _)
                | DataRead::MetadataAndResourceSize(_, _)
                | DataRead::ResourceSize(_)
                | DataRead::Exists(_),
            )
            | (
                DataRead::ResourceSize(_),
                DataRead::Versioned(_, _, _)
                | DataRead::MetadataAndResourceSize(_, _)
                | DataRead::Metadata(_)
                | DataRead::Exists(_),
            )
            | (
                DataRead::Exists(_),
                DataRead::Versioned(_, _, _)
                | DataRead::MetadataAndResourceSize(_, _)
                | DataRead::Metadata(_)
                | DataRead::ResourceSize(_),
            ) => false,
        }
    }

    // A convenience method, since the same key can be read in different modes, producing
    // different DataRead / ReadKinds. Returns true if self has >= kind than other, i.e.
    // contains more or equal information, and is consistent with the information in other.
    fn compare_data_reads<V: TransactionWrite + PartialEq>(
        &self,
        self_read: &DataRead<V>,
        other_read: &DataRead<V>,
    ) -> DataReadComparison {
        let self_kind = self_read.get_kind();
        let other_kind = other_read.get_kind();

        if self_kind == other_kind {
            // Optimization to avoid unnecessary clone in convert_to (because contains
            // method is called during validation).
            if self.data_read_equals(self_read, other_read) {
                DataReadComparison::Contains
            } else {
                DataReadComparison::Inconsistent
            }
        } else {
            match self_read.convert_to(&other_kind) {
                Some(value) => {
                    if self.data_read_equals(&value, other_read) {
                        DataReadComparison::Contains
                    } else {
                        DataReadComparison::Inconsistent
                    }
                },
                None => DataReadComparison::Insufficient,
            }
        }
    }
}

/// Additional state regarding groups that may be provided to the VM during transaction
/// execution and is captured. There may be a DataRead per tag within the group, and also
/// the group size, computed based on speculative information in MVHashMap, by "collecting"
/// over the latest contents present in the group, i.e. the respective tags and values (in
/// this sense, group size is even more speculative than other captured information, as it
/// does not depend on a single "latest" entry, but collected sizes of many "latest" entries).
#[derive(Derivative, Clone)]
#[derivative(Default(bound = ""))]
pub(crate) struct GroupRead<T: Transaction> {
    /// The size of the resource group can be read (used for gas charging).
    pub(crate) collected_size: Option<ResourceGroupSize>,
    /// Reads to individual resources in the group, keyed by a tag.
    pub(crate) inner_reads: FastHashMap<T::Tag, DataRead<T::Value>>,
}

/// Defines different ways `DelayedFieldResolver` can be used to read its values
/// from the state.
/// The enum variants should not be re-ordered, as it defines a relation
/// HistoryBounded < Value
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DelayedFieldReadKind {
    /// The returned value is guaranteed to be correct.
    HistoryBounded,
    /// The returned value is based on last committed value, ignoring
    /// any pending changes.
    Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DelayedFieldRead {
    // Represents a full read - that value has been returned to the caller,
    // meaning that read is valid only if value is identical.
    Value {
        value: DelayedFieldValue,
    },
    // Represents a restricted read - where a range of values that satisfy DeltaHistory
    // are all valid and produce the same outcome.
    // Only boolean outcomes of "try_add_delta" operations have been returned to the caller,
    // and so we need to respect that those return the same outcome when doing the validation.
    // Running inner_aggregator_value is kept only for internal bookkeeping - and is used to
    // as a value against which results are computed, but is not checked for read validation.
    // Only aggregators can be in the HistoryBounded state.
    HistoryBounded {
        restriction: DeltaHistory,
        max_value: u128,
        inner_aggregator_value: u128,
    },
}

impl DelayedFieldRead {
    fn get_kind(&self) -> DelayedFieldReadKind {
        use DelayedFieldRead::*;
        match self {
            Value { .. } => DelayedFieldReadKind::Value,
            HistoryBounded { .. } => DelayedFieldReadKind::HistoryBounded,
        }
    }

    /// If the reads contains sufficient information, return it, otherwise return None
    pub(crate) fn filter_by_kind(
        &self,
        min_kind: DelayedFieldReadKind,
    ) -> Option<DelayedFieldRead> {
        let self_kind = self.get_kind();
        // Respecting the ordering based on information: HistoryBounded < Value
        if self_kind >= min_kind {
            Some(self.clone())
        } else {
            None
        }
    }

    // A convenience method, since the same key can be read in different modes, producing
    // different DataRead / ReadKinds. Returns true if self has >= kind than other, i.e.
    // contains more or equal information, and is consistent with the information in other.
    fn contains(&self, other: &DelayedFieldRead) -> DataReadComparison {
        use DelayedFieldRead::*;
        match (&self, other) {
            (Value { value: v1, .. }, Value { value: v2, .. }) => {
                if v1 == v2 {
                    DataReadComparison::Contains
                } else {
                    DataReadComparison::Inconsistent
                }
            },
            (
                HistoryBounded {
                    restriction: h1,
                    inner_aggregator_value: v1,
                    max_value: m1,
                },
                HistoryBounded {
                    restriction: h2,
                    inner_aggregator_value: v2,
                    max_value: m2,
                },
            ) => {
                if v1 == v2 && m1 == m2 && h1.stricter_than(h2) {
                    DataReadComparison::Contains
                } else {
                    DataReadComparison::Inconsistent
                }
            },
            (HistoryBounded { .. }, Value { .. }) => DataReadComparison::Insufficient,
            (
                Value { value: v1 },
                HistoryBounded {
                    restriction: h2,
                    max_value: m2,
                    ..
                },
            ) => {
                if let Ok(v1) = v1.clone().into_aggregator_value() {
                    if h2.validate_against_base_value(v1, *m2).is_ok() {
                        DataReadComparison::Contains
                    } else {
                        DataReadComparison::Inconsistent
                    }
                } else {
                    DataReadComparison::Inconsistent
                }
            },
        }
    }
}

/// Represents a module read, either from global module cache that spans multiple blocks, or from
/// per-block cache used by block executor to add committed modules. When transaction reads a
/// module, it should first check the read-set here, to ensure that if some module A has been read,
/// the same A is read again within the same transaction.
enum ModuleRead<DC, VC, S> {
    /// Read from the global module cache. Modules in this cache have storage version, but require
    /// different validation - a check that they have not been overridden.
    GlobalCache(Arc<ModuleCode<DC, VC, S>>),
    /// Read from per-block cache that contains committed (by specified transaction) and newly
    /// loaded from storage (i.e., not yet moved to global module cache) modules.
    PerBlockCache(Option<(Arc<ModuleCode<DC, VC, S>>, Option<TxnIndex>)>),
}

/// Represents a result of a read from [CapturedReads] when they are used as the transaction-level
/// cache.
#[derive(Debug, Eq, PartialEq)]
pub enum CacheRead<T> {
    Hit(T),
    Miss,
}

/// Serves as a "read-set" of a transaction execution, and provides APIs for capturing reads,
/// resolving new reads based on already captured reads when possible, and for validation.
///
/// All reads must first be resolved from CapturedReads. If not possible, then the proper
/// resolution from MVHashMap/storage should be captured. This enforces an invariant that
/// 'capture_read' will never be called with a read that can be resolved from the already
/// captured variant (e.g. Size, Metadata, or exists if SizeAndMetadata is already captured).
pub struct CapturedReads<T: Transaction, K, DC, VC, S> {
    data_reads: FastHashMap<T::Key, DataRead<T::Value>>,
    group_reads: FastHashMap<T::Key, GroupRead<T>>,
    delayed_field_reads: FastHashMap<DelayedFieldID, DelayedFieldRead>,

    module_reads: hashbrown::HashMap<K, ModuleRead<DC, VC, S>>,

    /// If there is a speculative failure (e.g. delta application failure, or an observed
    /// inconsistency), the transaction output is irrelevant (must be discarded and transaction
    /// re-executed). We have two global flags, one for speculative failures regarding
    /// delayed fields, and the second for all other speculative failures, because these
    /// require different validation behavior (delayed fields are validated commit-time).
    delayed_field_speculative_failure: bool,
    non_delayed_field_speculative_failure: bool,
    /// Set if the invariant on CapturedReads intended use is violated. Leads to an alert
    /// and sequential execution fallback.
    incorrect_use: bool,

    data_read_comparator: DataReadComparator,
}

impl<T: Transaction, K, DC, VC, S> Default for CapturedReads<T, K, DC, VC, S> {
    fn default() -> Self {
        Self::new(None)
    }
}

impl<T: Transaction, K, DC, VC, S> CapturedReads<T, K, DC, VC, S> {
    pub(crate) fn new(blockstm_v2_incarnation: Option<Incarnation>) -> Self {
        Self {
            data_reads: FastHashMap::default(),
            group_reads: FastHashMap::default(),
            delayed_field_reads: FastHashMap::default(),
            module_reads: hashbrown::HashMap::new(),
            delayed_field_speculative_failure: false,
            non_delayed_field_speculative_failure: false,
            incorrect_use: false,
            data_read_comparator: DataReadComparator::new(blockstm_v2_incarnation),
        }
    }
}

#[derive(Debug)]
enum UpdateResult {
    Inserted,
    Updated,
    IncorrectUse(String),
    // Inconsistency makes it to VMError, and while it should not get committed,
    // we still do not include read-specific error information.
    Inconsistency,
}

impl<T, K, DC, VC, S> CapturedReads<T, K, DC, VC, S>
where
    T: Transaction,
    K: Hash + Eq + Ord + Clone,
    VC: Deref<Target = Arc<DC>>,
    S: WithSize,
{
    pub(crate) fn blockstm_v2_incarnation(&self) -> Option<Incarnation> {
        self.data_read_comparator.blockstm_v2_incarnation
    }

    // Return an iterator over the captured reads.
    pub(crate) fn get_read_values_with_delayed_fields<SV: TStateView<Key = T::Key>>(
        &self,
        view: &LatestView<T, SV>,
        delayed_write_set_ids: &HashSet<DelayedFieldID>,
        skip: &HashSet<T::Key>,
    ) -> Result<BTreeMap<T::Key, (StateValueMetadata, u64, TriompheArc<MoveTypeLayout>)>, PanicError>
    {
        self.data_reads
            .iter()
            .filter_map(|(key, data_read)| {
                if skip.contains(key) {
                    return None;
                }

                if let DataRead::Versioned(_version, value, Some(layout)) = data_read {
                    view.filter_value_for_exchange(value, layout, delayed_write_set_ids, key)
                } else {
                    None
                }
            })
            .collect()
    }

    // Return an iterator over the captured group reads that contain a delayed field
    pub(crate) fn get_group_read_values_with_delayed_fields<'a>(
        &'a self,
        skip: &'a HashSet<T::Key>,
    ) -> impl Iterator<Item = (&'a T::Key, &'a GroupRead<T>)> {
        self.group_reads.iter().filter(|(key, group_read)| {
            !skip.contains(key)
                && group_read
                    .inner_reads
                    .iter()
                    .any(|(_, data_read)| matches!(data_read, DataRead::Versioned(_, _, Some(_))))
        })
    }

    // Given a hashmap entry for a key, incorporate a new DataRead. This checks
    // consistency and ensures that the most comprehensive read is recorded.
    //
    // Required usage pattern: if existing entry contains enough information to
    // deduce the read, update_entry should not be called by the caller (i.e.
    // the need to cache the read must already be established).
    fn update_entry<Q, V: TransactionWrite + PartialEq>(
        entry: Entry<Q, DataRead<V>>,
        read: DataRead<V>,
        data_read_comparator: &DataReadComparator,
    ) -> UpdateResult {
        match entry {
            Vacant(e) => {
                e.insert(read);
                UpdateResult::Inserted
            },
            Occupied(mut e) => {
                let existing_read = e.get_mut();

                if existing_read.merge_metadata_and_size(&read) {
                    // First, try to combine metadata and size information.
                    return UpdateResult::Updated;
                }

                if read.get_kind() == existing_read.get_kind() {
                    // Incorrect use takes precedence over any inconsistency.
                    return UpdateResult::IncorrectUse(format!(
                        "Read {:?} must be resolved from a stored read {:?} of same kind",
                        read, existing_read
                    ));
                }

                // In all other cases, new read must have more information.
                match data_read_comparator.compare_data_reads(&read, existing_read) {
                    DataReadComparison::Contains => {
                        *existing_read = read;
                        UpdateResult::Updated
                    },
                    DataReadComparison::Inconsistent => UpdateResult::Inconsistency,
                    DataReadComparison::Insufficient => UpdateResult::IncorrectUse(format!(
                        "Read {:?} must be resolved from stored read {:?} of higher kind",
                        read, existing_read
                    )),
                }
            },
        }
    }

    pub(crate) fn capture_group_size(
        &mut self,
        group_key: T::Key,
        group_size: ResourceGroupSize,
    ) -> anyhow::Result<()> {
        let group = self.group_reads.entry(group_key).or_default();

        if let Some(recorded_size) = group.collected_size {
            if recorded_size != group_size {
                bail!("Inconsistent recorded group size");
            }
        }

        group.collected_size = Some(group_size);
        Ok(())
    }

    pub(crate) fn group_size(&self, group_key: &T::Key) -> Option<ResourceGroupSize> {
        self.group_reads
            .get(group_key)
            .and_then(|group| group.collected_size)
    }

    // Note: capture_group_read converts inconsistencies to PartialVMError, while
    // capture_data_read below uses Ok(ReadResult::HaltSpeculativeExecution), which
    // is mapped in view.rs. TODO: we may want to unify the interfaces / handling.
    pub(crate) fn capture_group_read(
        &mut self,
        group_key: T::Key,
        tag: T::Tag,
        data_read: DataRead<T::Value>,
        target_kind: &ReadKind,
    ) -> PartialVMResult<GroupReadResult> {
        let data_read = data_read.convert_to(target_kind).ok_or_else(|| {
            // The read could not be converted to target kind. This should not happen due
            // to concurrency, so we return PanicError which internally logs an error and
            // set the incorrect_use flag.
            self.incorrect_use = true;
            code_invariant_error("Couldn't convert a value from versioned group map")
        })?;

        match self.capture_read(group_key, Some(tag), data_read.clone()) {
            Ok(_) => Ok(GroupReadResult::from_data_read(data_read)),
            Err(PanicOr::CodeInvariantError(e)) => Err(code_invariant_error(e).into()),
            Err(PanicOr::Or(_)) => Err(PartialVMError::new(
                StatusCode::SPECULATIVE_EXECUTION_ABORT_ERROR,
            )
            .with_message(
                "Inconsistency in group data reads (must be due to speculation)".to_string(),
            )),
        }
    }

    pub(crate) fn capture_data_read(
        &mut self,
        group_key: T::Key,
        data_read: DataRead<T::Value>,
        target_kind: &ReadKind,
    ) -> PartialVMResult<ReadResult> {
        let data_read = data_read.convert_to(target_kind).ok_or_else(|| {
            // The read could not be converted to target kind. This should not happen due
            // to concurrency, so we return PanicError which internally logs an error and
            // set the incorrect_use flag.
            self.incorrect_use = true;
            code_invariant_error("Couldn't convert a value from versioned data map")
        })?;

        match self.capture_read(group_key, None, data_read.clone()) {
            Ok(_) => Ok(ReadResult::from_data_read(data_read)),
            Err(PanicOr::CodeInvariantError(e)) => Err(code_invariant_error(e).into()),
            Err(PanicOr::Or(())) => Ok(ReadResult::HaltSpeculativeExecution(
                "Inconsistency in data reads (must be due to speculation)".to_string(),
            )),
        }
    }

    // () in PanicOr<()> corresponds to delayed_field_speculative_failure, and gets
    // translated to HaltSpeculativeExecution (for ReadResult or GroupReadResult).
    // Incorrect use is handled by setting incorrect_use and returning PanicError.
    fn capture_read(
        &mut self,
        state_key: T::Key,
        maybe_tag: Option<T::Tag>,
        read: DataRead<T::Value>,
    ) -> Result<(), PanicOr<()>> {
        let ret = match maybe_tag {
            Some(tag) => {
                let group = self.group_reads.entry(state_key).or_default();
                Self::update_entry(
                    group.inner_reads.entry(tag),
                    read,
                    &self.data_read_comparator,
                )
            },
            None => Self::update_entry(
                self.data_reads.entry(state_key),
                read,
                &self.data_read_comparator,
            ),
        };

        match ret {
            UpdateResult::IncorrectUse(m) => {
                self.incorrect_use = true;
                Err(code_invariant_error(m).into())
            },
            UpdateResult::Inconsistency => {
                self.non_delayed_field_speculative_failure = true;
                Err(PanicOr::Or(()))
            },
            UpdateResult::Inserted | UpdateResult::Updated => Ok(()),
        }
    }

    // If maybe_tag is provided, then we check the group, otherwise, normal reads.
    pub(crate) fn get_by_kind(
        &self,
        state_key: &T::Key,
        maybe_tag: Option<&T::Tag>,
        kind: ReadKind,
    ) -> Option<DataRead<T::Value>> {
        assert!(
            kind != ReadKind::Metadata || maybe_tag.is_none(),
            "May not request metadata of a group member"
        );

        match maybe_tag {
            Some(tag) => self
                .group_reads
                .get(state_key)
                .and_then(|group| group.inner_reads.get(tag).and_then(|r| r.convert_to(&kind))),
            None => self
                .data_reads
                .get(state_key)
                .and_then(|r| r.convert_to(&kind)),
        }
    }

    pub(crate) fn capture_delayed_field_read(
        &mut self,
        id: DelayedFieldID,
        update: bool,
        read: DelayedFieldRead,
    ) -> Result<(), PanicOr<DelayedFieldsSpeculativeError>> {
        let result = match self.delayed_field_reads.entry(id) {
            Vacant(e) => {
                e.insert(read);
                UpdateResult::Inserted
            },
            Occupied(mut e) => {
                let existing_read = e.get_mut();
                let read_kind = read.get_kind();
                let existing_kind = existing_read.get_kind();
                if read_kind < existing_kind || (!update && read_kind == existing_kind) {
                    UpdateResult::IncorrectUse(format!(
                        "Incorrect use capture_delayed_field_read, read {:?}, existing {:?}",
                        read, existing_read
                    ))
                } else {
                    match read.contains(existing_read) {
                        DataReadComparison::Contains => {
                            *existing_read = read;
                            UpdateResult::Updated
                        },
                        // Handled immediately below.
                        DataReadComparison::Inconsistent => UpdateResult::Inconsistency,
                        DataReadComparison::Insufficient => UpdateResult::IncorrectUse(format!(
                            "Incorrect use capture_delayed_field_read, {:?} insufficient for {:?}",
                            read, existing_read
                        )),
                    }
                }
            },
        };

        match result {
            UpdateResult::IncorrectUse(m) => {
                self.incorrect_use = true;
                Err(code_invariant_error(m).into())
            },
            UpdateResult::Inconsistency => {
                // Record speculative failure.
                self.delayed_field_speculative_failure = true;
                Err(PanicOr::Or(DelayedFieldsSpeculativeError::InconsistentRead))
            },
            UpdateResult::Updated | UpdateResult::Inserted => Ok(()),
        }
    }

    pub(crate) fn capture_delayed_field_read_error<E: std::fmt::Debug>(&mut self, e: &PanicOr<E>) {
        match e {
            PanicOr::CodeInvariantError(_) => self.incorrect_use = true,
            PanicOr::Or(_) => self.delayed_field_speculative_failure = true,
        };
    }

    pub(crate) fn get_delayed_field_by_kind(
        &self,
        id: &DelayedFieldID,
        min_kind: DelayedFieldReadKind,
    ) -> Option<DelayedFieldRead> {
        self.delayed_field_reads
            .get(id)
            .and_then(|r| r.filter_by_kind(min_kind))
    }

    pub(crate) fn is_incorrect_use(&self) -> bool {
        self.incorrect_use
    }

    fn validate_data_reads_impl<'a>(
        &'a self,
        iter: impl Iterator<Item = (&'a T::Key, &'a DataRead<T::Value>)>,
        data_map: &VersionedData<T::Key, ValueWithLayout<T::Value>>,
        idx_to_validate: TxnIndex,
    ) -> bool {
        use MVDataError::*;
        use MVDataOutput::*;
        for (key, read) in iter {
            // We use fetch_data even with BlockSTMv2, because we don't want to record reads.
            if !match data_map.fetch_data_no_record(key, idx_to_validate) {
                Ok(Versioned(version, value)) => {
                    matches!(
                        self.data_read_comparator.compare_data_reads(
                            &DataRead::from_value_with_layout(version, value),
                            read
                        ),
                        DataReadComparison::Contains
                    )
                },
                // Dependency implies a validation failure.
                Err(Dependency(_)) | Err(Uninitialized) => false,
            } {
                return false;
            }
        }
        true
    }

    pub(crate) fn validate_data_reads(
        &self,
        data_map: &VersionedData<T::Key, ValueWithLayout<T::Value>>,
        idx_to_validate: TxnIndex,
    ) -> bool {
        if self.non_delayed_field_speculative_failure {
            return false;
        }

        self.validate_data_reads_impl(self.data_reads.iter(), data_map, idx_to_validate)
    }

    /// Records the read to global cache that spans across multiple blocks.
    pub(crate) fn capture_global_cache_read(&mut self, key: K, read: Arc<ModuleCode<DC, VC, S>>) {
        self.module_reads.insert(key, ModuleRead::GlobalCache(read));
    }

    /// Records the read to per-block level cache.
    pub(crate) fn capture_per_block_cache_read(
        &mut self,
        key: K,
        read: Option<(Arc<ModuleCode<DC, VC, S>>, Option<TxnIndex>)>,
    ) {
        self.module_reads
            .insert(key, ModuleRead::PerBlockCache(read));
    }

    /// If the module has been previously read, returns it.
    pub(crate) fn get_module_read<Q>(
        &self,
        key: &Q,
    ) -> CacheRead<Option<(Arc<ModuleCode<DC, VC, S>>, Option<TxnIndex>)>>
    where
        Q: Hash + Equivalent<K>,
    {
        match self.module_reads.get(key) {
            Some(ModuleRead::PerBlockCache(read)) => CacheRead::Hit(read.clone()),
            Some(ModuleRead::GlobalCache(read)) => {
                // From global cache, we return a storage version.
                CacheRead::Hit(Some((read.clone(), None)))
            },
            None => CacheRead::Miss,
        }
    }

    /// For every module read that was captured, checks if the reads are still the same:
    ///   1. Entries read from the global module cache are not overridden.
    ///   2. Entries that were not in per-block cache before are still not there.
    ///   3. Entries that were in per-block cache have the same commit index.
    ///
    /// maybe_updated_module_keys set to None in BlockSTMv1, in which case all module reads
    /// are validated. BlockSTMv2 provides a set of module keys that were updated, and
    /// validation simply checks for an intersection with the captured module reads.
    pub(crate) fn validate_module_reads(
        &self,
        global_module_cache: &GlobalModuleCache<K, DC, VC, S>,
        per_block_module_cache: &SyncModuleCache<K, DC, VC, S, Option<TxnIndex>>,
        maybe_updated_module_keys: Option<&BTreeSet<K>>,
    ) -> bool {
        if self.non_delayed_field_speculative_failure {
            return false;
        }

        let validate = |key: &K, read: &ModuleRead<DC, VC, S>| match read {
            ModuleRead::GlobalCache(_) => global_module_cache.contains_not_overridden(key),
            ModuleRead::PerBlockCache(previous) => {
                let current_version = per_block_module_cache.get_module_version(key);
                let previous_version = previous.as_ref().map(|(_, version)| *version);
                current_version == previous_version
            },
        };

        match maybe_updated_module_keys {
            Some(updated_module_keys) if updated_module_keys.len() <= self.module_reads.len() => {
                // When updated_module_keys is smaller, iterate over it and lookup in module_reads
                updated_module_keys
                    .iter()
                    .filter(|&k| self.module_reads.contains_key(k))
                    .all(|key| validate(key, self.module_reads.get(key).unwrap()))
            },
            Some(updated_module_keys) => {
                // When module_reads is smaller, iterate over it and filter by updated_module_keys
                self.module_reads
                    .iter()
                    .filter(|(k, _)| updated_module_keys.contains(k))
                    .all(|(key, read)| validate(key, read))
            },
            None => self
                .module_reads
                .iter()
                .all(|(key, read)| validate(key, read)),
        }
    }

    pub(crate) fn validate_group_reads(
        &self,
        group_map: &VersionedGroupData<T::Key, T::Tag, ValueWithLayout<T::Value>>,
        idx_to_validate: TxnIndex,
    ) -> bool {
        use MVGroupError::*;

        if self.non_delayed_field_speculative_failure {
            return false;
        }

        self.group_reads.iter().all(|(key, group)| {
            let mut ret = true;
            if let Some(size) = group.collected_size {
                ret &= group_map.validate_group_size(key, idx_to_validate, size);
            }

            ret && group.inner_reads.iter().all(|(tag, r)| {
                match group_map.fetch_tagged_data_no_record(key, tag, idx_to_validate) {
                    Ok((version, v)) => {
                        matches!(
                            self.data_read_comparator.compare_data_reads(
                                &DataRead::from_value_with_layout(version, v),
                                r,
                            ),
                            DataReadComparison::Contains
                        )
                    },
                    Err(TagNotFound) => {
                        let sentinel_deletion =
                            TriompheArc::<T::Value>::new(TransactionWrite::from_state_value(None));
                        assert!(sentinel_deletion.is_deletion());
                        matches!(
                            self.data_read_comparator.compare_data_reads(
                                &DataRead::Versioned(Err(StorageVersion), sentinel_deletion, None),
                                r,
                            ),
                            DataReadComparison::Contains
                        )
                    },
                    Err(Dependency(_)) => false,
                    Err(Uninitialized) => {
                        unreachable!("May not be uninitialized if captured for validation");
                    },
                }
            })
        })
    }

    // This validation needs to be called at commit time
    // (as it internally uses read_latest_predicted_value to get the current value).
    pub(crate) fn validate_delayed_field_reads(
        &self,
        delayed_fields: &dyn TVersionedDelayedFieldView<DelayedFieldID>,
        idx_to_validate: TxnIndex,
    ) -> Result<bool, PanicError> {
        if self.delayed_field_speculative_failure {
            return Ok(false);
        }

        use MVDelayedFieldsError::*;
        for (id, read_value) in &self.delayed_field_reads {
            match delayed_fields.read_latest_predicted_value(
                id,
                idx_to_validate,
                ReadPosition::BeforeCurrentTxn,
            ) {
                Ok(current_value) => match read_value {
                    DelayedFieldRead::Value { value, .. } => {
                        if value != &current_value {
                            return Ok(false);
                        }
                    },
                    DelayedFieldRead::HistoryBounded {
                        restriction,
                        max_value,
                        ..
                    } => match restriction.validate_against_base_value(
                        current_value.into_aggregator_value()?,
                        *max_value,
                    ) {
                        Ok(_) => {},
                        Err(_) => {
                            return Ok(false);
                        },
                    },
                },
                Err(NotFound) | Err(Dependency(_)) | Err(DeltaApplicationFailure) => {
                    return Ok(false);
                },
            }
        }
        Ok(true)
    }

    pub(crate) fn mark_failure(&mut self, delayed_field_failure: bool) {
        if delayed_field_failure {
            self.delayed_field_speculative_failure = true;
        } else {
            self.non_delayed_field_speculative_failure = true;
        }
    }

    pub(crate) fn mark_incorrect_use(&mut self) {
        self.incorrect_use = true;
    }
}

impl<T, K, DC, VC, S> CapturedReads<T, K, DC, VC, S>
where
    T: Transaction,
    K: Hash + Eq + Ord + Clone + WithAddress + WithName,
    VC: Deref<Target = Arc<DC>>,
{
    pub(crate) fn get_read_summary(&self) -> FastHashSet<InputOutputKey<T::Key, T::Tag>> {
        let mut ret = FastHashSet::default();
        for (key, read) in &self.data_reads {
            if let DataRead::Versioned(_, _, _) = read {
                ret.insert(InputOutputKey::Resource(key.clone()));
            }
        }

        for (key, group_reads) in &self.group_reads {
            for (tag, read) in &group_reads.inner_reads {
                if let DataRead::Versioned(_, _, _) = read {
                    ret.insert(InputOutputKey::Group(key.clone(), tag.clone()));
                }
            }
        }

        // TODO(loader_v2): Test summaries are the same.
        for key in self.module_reads.keys() {
            let key = T::Key::from_address_and_module_name(key.address(), key.name());
            ret.insert(InputOutputKey::Resource(key));
        }

        for (key, read) in &self.delayed_field_reads {
            if let DelayedFieldRead::Value { .. } = read {
                ret.insert(InputOutputKey::DelayedField(*key));
            }
        }

        ret
    }
}

#[derive(Derivative)]
#[derivative(Default(bound = "", new = "true"))]
pub struct UnsyncReadSet<T: Transaction, K> {
    pub(crate) resource_reads: HashSet<T::Key>,
    pub(crate) group_reads: HashMap<T::Key, HashSet<T::Tag>>,
    pub(crate) delayed_field_reads: HashSet<DelayedFieldID>,
    module_reads: HashSet<K>,
    pub(crate) incorrect_use: bool,
}

impl<T, K> UnsyncReadSet<T, K>
where
    T: Transaction,
    K: Hash + Eq + Ord + Clone + WithAddress + WithName,
{
    /// Captures the module read for sequential execution.
    pub(crate) fn capture_module_read(&mut self, key: K) {
        self.module_reads.insert(key);
    }

    pub(crate) fn get_read_summary(&self) -> FastHashSet<InputOutputKey<T::Key, T::Tag>> {
        let mut ret = FastHashSet::default();
        for key in &self.resource_reads {
            ret.insert(InputOutputKey::Resource(key.clone()));
        }

        for (key, group_reads) in &self.group_reads {
            for tag in group_reads {
                ret.insert(InputOutputKey::Group(key.clone(), tag.clone()));
            }
        }

        for key in &self.module_reads {
            let key = T::Key::from_address_and_module_name(key.address(), key.name());
            ret.insert(InputOutputKey::Resource(key));
        }

        for key in &self.delayed_field_reads {
            ret.insert(InputOutputKey::DelayedField(*key));
        }

        ret
    }
}

/// A transaction's read set, validated against the multi-version data structures
/// to decide whether the transaction must re-execute. Abstracts the concrete
/// read-set representation so the executor does not depend on a specific VM's form.
pub trait TxnInput: Send + Sync {
    type Key: Send + Sync + Clone + Hash + Eq + Debug + 'static;
    type Tag: PartialOrd + Ord + Send + Sync + Clone + Hash + Eq + Debug + Serialize + 'static;
    type Value: SpeculativeValue + 'static;

    /// Returns true if the data reads are still consistent with the multi-version
    /// data map at the given validation index.
    fn validate_data_reads(
        &self,
        data_map: &VersionedData<Self::Key, Self::Value>,
        idx_to_validate: TxnIndex,
    ) -> bool;

    /// Returns true if the resource group reads are still consistent with the
    /// multi-version group data map at the given validation index.
    fn validate_group_reads(
        &self,
        group_map: &VersionedGroupData<Self::Key, Self::Tag, Self::Value>,
        idx_to_validate: TxnIndex,
    ) -> bool;

    /// Returns true if the delayed-field reads are still consistent with the
    /// versioned delayed fields at the given validation index.
    fn validate_delayed_field_reads(
        &self,
        delayed_fields: &dyn TVersionedDelayedFieldView<DelayedFieldID>,
        idx_to_validate: TxnIndex,
    ) -> Result<bool, PanicError>;

    /// Returns true if the module reads are still consistent with the code caches.
    /// Used for the legacy publishing flow when modules may have been upgraded
    /// concurrently within the block.
    fn legacy_validate_module_reads(
        &self,
        global_module_cache: &GlobalModuleCache<
            ModuleId,
            CompiledModule,
            Module,
            AptosModuleExtension,
        >,
        per_block_module_cache: &SyncModuleCache<
            ModuleId,
            CompiledModule,
            Module,
            AptosModuleExtension,
            Option<TxnIndex>,
        >,
        maybe_updated_module_keys: Option<&BTreeSet<ModuleId>>,
    ) -> bool;

    /// Records a delayed-field delta application failure so re-validation fails and
    /// the transaction re-executes.
    fn record_delayed_field_application_failure(&mut self);

    /// The incarnation whose reads were captured, used for BlockSTMv2 module validation.
    fn incarnation(&self) -> Option<Incarnation>;

    /// Returns true if capturing the read set hit a code-invariant violation.
    /// Such a read set is invalid and must be handled by the caller.
    fn is_incorrect_use(&self) -> bool;

    /// Keys read by this transaction.
    fn get_read_summary(&self) -> FastHashSet<InputOutputKey<Self::Key, Self::Tag>>;
}

/// The read set produced by the legacy Move VM path (captured via `LatestView`).
pub type CapturedReadSet<T> =
    CapturedReads<T, ModuleId, CompiledModule, Module, AptosModuleExtension>;

impl<T: Transaction> TxnInput for CapturedReadSet<T> {
    type Key = T::Key;
    type Tag = T::Tag;
    type Value = ValueWithLayout<T::Value>;

    fn validate_data_reads(
        &self,
        data_map: &VersionedData<T::Key, ValueWithLayout<T::Value>>,
        idx_to_validate: TxnIndex,
    ) -> bool {
        CapturedReads::validate_data_reads(self, data_map, idx_to_validate)
    }

    fn validate_group_reads(
        &self,
        group_map: &VersionedGroupData<T::Key, T::Tag, ValueWithLayout<T::Value>>,
        idx_to_validate: TxnIndex,
    ) -> bool {
        CapturedReads::validate_group_reads(self, group_map, idx_to_validate)
    }

    fn validate_delayed_field_reads(
        &self,
        delayed_fields: &dyn TVersionedDelayedFieldView<DelayedFieldID>,
        idx_to_validate: TxnIndex,
    ) -> Result<bool, PanicError> {
        CapturedReads::validate_delayed_field_reads(self, delayed_fields, idx_to_validate)
    }

    fn legacy_validate_module_reads(
        &self,
        global_module_cache: &GlobalModuleCache<
            ModuleId,
            CompiledModule,
            Module,
            AptosModuleExtension,
        >,
        per_block_module_cache: &SyncModuleCache<
            ModuleId,
            CompiledModule,
            Module,
            AptosModuleExtension,
            Option<TxnIndex>,
        >,
        maybe_updated_module_keys: Option<&BTreeSet<ModuleId>>,
    ) -> bool {
        CapturedReads::validate_module_reads(
            self,
            global_module_cache,
            per_block_module_cache,
            maybe_updated_module_keys,
        )
    }

    fn record_delayed_field_application_failure(&mut self) {
        self.capture_delayed_field_read_error(&PanicOr::Or(
            MVDelayedFieldsError::DeltaApplicationFailure,
        ));
    }

    fn incarnation(&self) -> Option<Incarnation> {
        self.blockstm_v2_incarnation()
    }

    fn is_incorrect_use(&self) -> bool {
        CapturedReads::is_incorrect_use(self)
    }

    fn get_read_summary(&self) -> FastHashSet<InputOutputKey<T::Key, T::Tag>> {
        CapturedReads::get_read_summary(self)
    }
}

/// The legacy Move VM's read set: BlockSTM (parallel) captures `CapturedReads`,
/// sequential execution captures an `UnsyncReadSet`. Adapts both behind one type
/// so the executor stores a single read-set type. The `validate_*` methods are
/// only reached for the parallel variant.
pub enum LegacyReads<T: Transaction> {
    Parallel(CapturedReadSet<T>),
    Sequential(UnsyncReadSet<T, ModuleId>),
}

impl<T: Transaction> TxnInput for LegacyReads<T> {
    type Key = T::Key;
    type Tag = T::Tag;
    type Value = ValueWithLayout<T::Value>;

    fn validate_data_reads(
        &self,
        data_map: &VersionedData<T::Key, ValueWithLayout<T::Value>>,
        idx_to_validate: TxnIndex,
    ) -> bool {
        match self {
            LegacyReads::Parallel(reads) => reads.validate_data_reads(data_map, idx_to_validate),
            LegacyReads::Sequential(_) => {
                unreachable!("Sequential execution does not validate reads")
            },
        }
    }

    fn validate_group_reads(
        &self,
        group_map: &VersionedGroupData<T::Key, T::Tag, ValueWithLayout<T::Value>>,
        idx_to_validate: TxnIndex,
    ) -> bool {
        match self {
            LegacyReads::Parallel(reads) => reads.validate_group_reads(group_map, idx_to_validate),
            LegacyReads::Sequential(_) => {
                unreachable!("Sequential execution does not validate reads")
            },
        }
    }

    fn validate_delayed_field_reads(
        &self,
        delayed_fields: &dyn TVersionedDelayedFieldView<DelayedFieldID>,
        idx_to_validate: TxnIndex,
    ) -> Result<bool, PanicError> {
        match self {
            LegacyReads::Parallel(reads) => {
                reads.validate_delayed_field_reads(delayed_fields, idx_to_validate)
            },
            LegacyReads::Sequential(_) => Err(code_invariant_error(
                "Sequential execution does not validate reads",
            )),
        }
    }

    fn legacy_validate_module_reads(
        &self,
        global_module_cache: &GlobalModuleCache<
            ModuleId,
            CompiledModule,
            Module,
            AptosModuleExtension,
        >,
        per_block_module_cache: &SyncModuleCache<
            ModuleId,
            CompiledModule,
            Module,
            AptosModuleExtension,
            Option<TxnIndex>,
        >,
        maybe_updated_module_keys: Option<&BTreeSet<ModuleId>>,
    ) -> bool {
        match self {
            LegacyReads::Parallel(reads) => reads.validate_module_reads(
                global_module_cache,
                per_block_module_cache,
                maybe_updated_module_keys,
            ),
            LegacyReads::Sequential(_) => {
                unreachable!("Sequential execution does not validate reads")
            },
        }
    }

    fn record_delayed_field_application_failure(&mut self) {
        match self {
            LegacyReads::Parallel(reads) => reads.capture_delayed_field_read_error(&PanicOr::Or(
                MVDelayedFieldsError::DeltaApplicationFailure,
            )),
            LegacyReads::Sequential(_) => {
                unreachable!(
                    "Sequential execution does not apply delayed field changes speculatively"
                )
            },
        }
    }

    fn incarnation(&self) -> Option<Incarnation> {
        match self {
            LegacyReads::Parallel(reads) => reads.blockstm_v2_incarnation(),
            LegacyReads::Sequential(_) => None,
        }
    }

    fn is_incorrect_use(&self) -> bool {
        match self {
            LegacyReads::Parallel(reads) => reads.is_incorrect_use(),
            LegacyReads::Sequential(reads) => reads.incorrect_use,
        }
    }

    fn get_read_summary(&self) -> FastHashSet<InputOutputKey<T::Key, T::Tag>> {
        match self {
            LegacyReads::Parallel(reads) => reads.get_read_summary(),
            LegacyReads::Sequential(reads) => reads.get_read_summary(),
        }
    }
}

/// A module storage view that retrieves modules from a captured read-set snapshot.
///
/// This is used during trace replay to ensure modules are resolved from execution-time state, not
/// from the current cache state (which may have been updated by subsequent transactions). This
/// prevents race conditions where transaction A executes at time T1 with code state S1, commits,
/// then transaction B publishes new modules (code state S2), and finally A's post-commit replay
/// runs at time T3 - without this snapshot view, replay would incorrectly see code state S2 and
/// not state S1.
pub(crate) struct SnapshotModuleView<'a> {
    /// Reference to the captured reads containing the module snapshot from execution time.
    captured_module_reads:
        &'a hashbrown::HashMap<ModuleId, ModuleRead<CompiledModule, Module, AptosModuleExtension>>,
    /// Runtime environment for accessing VM config and other shared state.
    runtime_environment: &'a RuntimeEnvironment,
}

impl<'a> SnapshotModuleView<'a> {
    pub(crate) fn new<T: Transaction>(
        captured_reads: &'a CapturedReads<
            T,
            ModuleId,
            CompiledModule,
            Module,
            AptosModuleExtension,
        >,
        runtime_environment: &'a RuntimeEnvironment,
    ) -> Self {
        Self {
            captured_module_reads: &captured_reads.module_reads,
            runtime_environment,
        }
    }

    fn get_module_read(
        &self,
        address: &AccountAddress,
        module_name: &IdentStr,
    ) -> VMResult<&ModuleRead<CompiledModule, Module, AptosModuleExtension>> {
        self.captured_module_reads
            .get(&(address, module_name))
            .ok_or_else(|| {
                // Module has to be in the read-set during execution.
                PartialVMError::new(StatusCode::UNKNOWN_INVARIANT_VIOLATION_ERROR)
                    .with_message(format!(
                        "Module {}::{} does not exist in read-set snapshot",
                        address.to_hex_literal(),
                        module_name,
                    ))
                    .finish(Location::Undefined)
            })
    }
}

impl WithRuntimeEnvironment for SnapshotModuleView<'_> {
    fn runtime_environment(&self) -> &RuntimeEnvironment {
        self.runtime_environment
    }
}

// No-op: no need for layouts in snapshot.
impl NoOpLayoutCache for SnapshotModuleView<'_> {}

impl ModuleStorage for SnapshotModuleView<'_> {
    fn unmetered_check_module_exists(
        &self,
        address: &AccountAddress,
        module_name: &IdentStr,
    ) -> VMResult<bool> {
        match self.get_module_read(address, module_name)? {
            ModuleRead::GlobalCache(_) => Ok(true),
            ModuleRead::PerBlockCache(code) => Ok(code.is_some()),
        }
    }

    fn unmetered_get_module_bytes(
        &self,
        address: &AccountAddress,
        module_name: &IdentStr,
    ) -> VMResult<Option<Bytes>> {
        match self.get_module_read(address, module_name)? {
            ModuleRead::GlobalCache(code) => Ok(Some(code.extension().bytes().clone())),
            ModuleRead::PerBlockCache(code) => {
                Ok(code.as_ref().map(|(c, _)| c.extension().bytes().clone()))
            },
        }
    }

    fn unmetered_get_module_hash_and_size(
        &self,
        address: &AccountAddress,
        module_name: &IdentStr,
    ) -> VMResult<Option<([u8; 32], usize)>> {
        match self.get_module_read(address, module_name)? {
            ModuleRead::GlobalCache(code) => Ok(Some((
                *code.extension().hash(),
                code.extension().size_in_bytes(),
            ))),
            ModuleRead::PerBlockCache(code) => Ok(code
                .as_ref()
                .map(|(c, _)| (*c.extension().hash(), c.extension().size_in_bytes()))),
        }
    }

    fn unmetered_get_module_size(
        &self,
        address: &AccountAddress,
        module_name: &IdentStr,
    ) -> VMResult<Option<usize>> {
        match self.get_module_read(address, module_name)? {
            ModuleRead::GlobalCache(code) => Ok(Some(code.extension().bytes().len())),
            ModuleRead::PerBlockCache(code) => {
                Ok(code.as_ref().map(|(c, _)| c.extension().bytes().len()))
            },
        }
    }

    fn unmetered_get_deserialized_module(
        &self,
        address: &AccountAddress,
        module_name: &IdentStr,
    ) -> VMResult<Option<Arc<CompiledModule>>> {
        match self.get_module_read(address, module_name)? {
            ModuleRead::GlobalCache(code) => Ok(Some(code.code().deserialized().clone())),
            ModuleRead::PerBlockCache(code) => {
                Ok(code.as_ref().map(|(c, _)| c.code().deserialized().clone()))
            },
        }
    }

    fn unmetered_get_eagerly_verified_module(
        &self,
        _address: &AccountAddress,
        _module_name: &IdentStr,
    ) -> VMResult<Option<Arc<Module>>> {
        // Snapshot module view does not need to support eagerly verified loading of modules
        // because it is only used lazily.
        Err(
            PartialVMError::new_invariant_violation("Eager verification is not supported")
                .finish(Location::Undefined),
        )
    }

    fn unmetered_get_lazily_verified_module(
        &self,
        module_id: &ModuleId,
    ) -> VMResult<Option<Arc<Module>>> {
        let code = match self.get_module_read(module_id.address(), module_id.name())? {
            ModuleRead::GlobalCache(code) => Some(code.code()),
            ModuleRead::PerBlockCache(code) => code.as_ref().map(|(c, _)| c.code()),
        };
        match code {
            None => Ok(None),
            Some(code) => {
                if code.is_verified() {
                    Ok(Some(code.verified().clone()))
                } else {
                    // Should not happen: read-set records verification results.
                    Err(PartialVMError::new_invariant_violation(format!(
                        "Verified module {}::{} does not exist in read-set",
                        module_id.address(),
                        module_id.name()
                    ))
                    .finish(Location::Undefined))
                }
            },
        }
    }

    #[cfg(fuzzing)]
    fn unmetered_get_module_skip_verification(
        &self,
        _address: &AccountAddress,
        _module_name: &IdentStr,
    ) -> VMResult<Option<Arc<Module>>> {
        Ok(None)
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::{
        code_cache_global::GlobalModuleCache,
        combinatorial_tests::{
            mock_executor::MockEvent,
            types::{raw_metadata, KeyType, ValueType},
        },
    };
    use aptos_mvhashmap::{types::StorageVersion, MVHashMap};
    use claims::{
        assert_err, assert_matches, assert_none, assert_ok, assert_ok_eq, assert_some_eq,
    };
    use move_vm_types::{
        code::{
            mock_deserialized_code, mock_verified_code, MockDeserializedCode, MockExtension,
            MockVerifiedCode, ModuleCache,
        },
        delayed_values::delayed_field_id::DelayedFieldID,
    };
    use test_case::test_case;

    // Macro to reduce code duplication for CapturedReads type parameters
    // TODO(BlockSTMv2): Test w. BlockSTMv2 data read comparator.
    macro_rules! test_captured_reads {
        (update_entry, $entry:expr, $read:expr) => {
            CapturedReads::<
                TestTransactionType,
                u32,
                MockDeserializedCode,
                MockVerifiedCode,
                MockExtension,
            >::update_entry($entry, $read, &DataReadComparator::new(None))
        };
        (new) => {
            CapturedReads::<
                TestTransactionType,
                u32,
                MockDeserializedCode,
                MockVerifiedCode,
                MockExtension,
            >::new(None)
        };
    }

    #[test_case(false)]
    #[test_case(true)]
    fn test_metadata_size_merge_success(direction: bool) {
        let metadata = Some(raw_metadata(1));
        let size = Some(42u64);
        // Test Metadata + ResourceSize -> MetadataAndResourceSize
        let metadata_read = DataRead::Metadata::<ValueType>(metadata.clone());
        let size_read = DataRead::ResourceSize::<ValueType>(size);

        // Merge should succeed.
        let ret = if direction {
            let mut ret = metadata_read.clone();
            assert!(ret.merge_metadata_and_size(&size_read));
            ret
        } else {
            let mut ret = size_read.clone();
            assert!(ret.merge_metadata_and_size(&metadata_read));
            ret
        };

        // Check that metadata_read is now MetadataAndResourceSize
        if let DataRead::MetadataAndResourceSize(merged_metadata, merged_size) = ret {
            assert_eq!(merged_metadata, metadata);
            assert_eq!(merged_size, size);
        } else {
            panic!("Expected MetadataAndResourceSize after merge");
        }
    }

    #[test]
    fn merge_metadata_and_size() {
        // Create test data
        let metadata = Some(raw_metadata(1));
        let size = Some(42u64);
        let exists_value = true;

        // Test case 3: self is Metadata, other is not ResourceSize - merge should fail
        let mut metadata_read = DataRead::Metadata::<ValueType>(metadata.clone());
        let mut size_read = DataRead::ResourceSize::<ValueType>(size);
        let mut exists_read = DataRead::Exists::<ValueType>(exists_value);
        let versioned_read = DataRead::Versioned::<ValueType>(
            Err(StorageVersion),
            TriompheArc::new(ValueType::with_len_and_metadata(
                1,
                StateValueMetadata::none(),
            )),
            None,
        );
        let mut metadata_and_size_read =
            DataRead::MetadataAndResourceSize::<ValueType>(metadata.clone(), size);

        // Merge should fail
        assert!(!metadata_read.merge_metadata_and_size(&exists_read));
        assert!(!size_read.merge_metadata_and_size(&exists_read));
        assert!(!metadata_read.merge_metadata_and_size(&versioned_read));
        assert!(!size_read.merge_metadata_and_size(&versioned_read));
        assert!(!metadata_read.merge_metadata_and_size(&metadata_and_size_read));
        assert!(!size_read.merge_metadata_and_size(&metadata_and_size_read));

        // metadata_read should remain unchanged
        if let DataRead::Metadata(unchanged_metadata) = &metadata_read {
            assert_eq!(*unchanged_metadata, metadata);
        } else {
            panic!("Expected Metadata to remain unchanged");
        }
        // size_read should remain unchanged
        if let DataRead::ResourceSize(unchanged_size) = &size_read {
            assert_eq!(*unchanged_size, size);
        } else {
            panic!("Expected ResourceSize to remain unchanged");
        }

        // Merge should fail exists_read should remain unchanged.
        assert!(!exists_read.merge_metadata_and_size(&versioned_read));
        if let DataRead::Exists(unchanged_exists) = exists_read {
            assert_eq!(unchanged_exists, exists_value);
        } else {
            panic!("Expected Exists to remain unchanged");
        }

        assert!(!metadata_and_size_read.merge_metadata_and_size(&size_read));
        assert!(!metadata_and_size_read.merge_metadata_and_size(&metadata_read));
    }

    #[test]
    fn data_read_kind() {
        // Test that get_kind returns the proper kind for data read instances.
        assert_eq!(
            DataRead::Versioned(
                Err(StorageVersion),
                TriompheArc::new(ValueType::with_len_and_metadata(
                    1,
                    StateValueMetadata::none()
                )),
                None,
            )
            .get_kind(),
            ReadKind::Value
        );
        assert_eq!(
            DataRead::Metadata::<ValueType>(Some(StateValueMetadata::none())).get_kind(),
            ReadKind::Metadata
        );
        assert_eq!(
            DataRead::Metadata::<ValueType>(None).get_kind(),
            ReadKind::Metadata
        );
        assert_eq!(
            DataRead::Exists::<ValueType>(true).get_kind(),
            ReadKind::Exists
        );
        assert_eq!(
            DataRead::Exists::<ValueType>(false).get_kind(),
            ReadKind::Exists
        );
    }

    macro_rules! assert_inconsistent_same_kind {
        ($x:expr, $y:expr) => {{
            let data_read_comparator = DataReadComparator::new(None);
            assert_ne!($x, $y);
            assert_ne!($y, $x);
            assert_matches!(
                data_read_comparator.compare_data_reads(&$x, &$y),
                DataReadComparison::Inconsistent
            );
            assert_matches!(
                data_read_comparator.compare_data_reads(&$y, &$x),
                DataReadComparison::Inconsistent
            );
        }};
    }

    macro_rules! assert_inconsistent_downcast {
        ($x:expr, $y:expr) => {{
            let data_read_comparator = DataReadComparator::new(None);
            assert_ne!($x, $y);
            assert_ne!($y, $x);
            assert_matches!(
                data_read_comparator.compare_data_reads(&$x, &$y),
                DataReadComparison::Inconsistent
            );
            assert_matches!(
                data_read_comparator.compare_data_reads(&$y, &$x),
                DataReadComparison::Insufficient
            );
        }};
    }

    macro_rules! assert_contains {
        ($x:expr, $y:expr) => {{
            let data_read_comparator = DataReadComparator::new(None);
            assert_some_eq!($x.convert_to(&$y.get_kind()), $y);
            assert_matches!(
                data_read_comparator.compare_data_reads(&$x, &$y),
                DataReadComparison::Contains
            );
        }};
    }

    macro_rules! assert_insufficient {
        ($x:expr, $y:expr) => {{
            let data_read_comparator = DataReadComparator::new(None);
            assert_none!($x.convert_to(&$y.get_kind()));
            assert_matches!(
                data_read_comparator.compare_data_reads(&$x, &$y),
                DataReadComparison::Insufficient
            );
        }};
    }

    #[test]
    fn as_contained_kind() {
        // Legacy state values do not have metadata.
        let versioned_legacy = DataRead::Versioned(
            Err(StorageVersion),
            TriompheArc::new(ValueType::with_len_and_metadata(
                1,
                StateValueMetadata::none(),
            )),
            None,
        );
        let versioned_deletion = DataRead::Versioned(
            Ok((5, 1)),
            TriompheArc::new(ValueType::with_len_and_metadata(
                0,
                StateValueMetadata::none(),
            )),
            None,
        );
        let versioned_with_metadata = DataRead::Versioned(
            Ok((7, 0)),
            TriompheArc::new(ValueType::with_len_and_metadata(2, raw_metadata(1))),
            None,
        );
        let deletion_metadata = DataRead::Metadata(None);
        let legacy_metadata = DataRead::Metadata(Some(StateValueMetadata::none()));
        let metadata = DataRead::Metadata(Some(raw_metadata(1)));
        let exists = DataRead::Exists(true);
        let not_exists = DataRead::Exists(false);

        // Test contains & downcast.
        assert_contains!(versioned_legacy, legacy_metadata);
        assert_contains!(versioned_legacy, exists);
        assert_contains!(legacy_metadata, exists);
        // Same checks for deletion.
        assert_contains!(versioned_deletion, deletion_metadata);
        assert_contains!(versioned_deletion, not_exists);
        assert_contains!(deletion_metadata, not_exists);
        // Same checks with real metadata.
        assert_contains!(versioned_with_metadata, metadata);
        assert_contains!(versioned_with_metadata, exists);
        assert_contains!(metadata, exists);

        // Test upcast.
        assert_insufficient!(legacy_metadata, versioned_legacy);
        assert_insufficient!(deletion_metadata, versioned_legacy);
        assert_insufficient!(exists, versioned_legacy);
        assert_insufficient!(not_exists, versioned_legacy);
        assert_insufficient!(exists, legacy_metadata);
        assert_insufficient!(not_exists, legacy_metadata);

        // Test inconsistency at the same kind.
        assert_inconsistent_same_kind!(exists, not_exists);
        assert_inconsistent_same_kind!(deletion_metadata, legacy_metadata);
        assert_inconsistent_same_kind!(deletion_metadata, metadata);
        assert_inconsistent_same_kind!(legacy_metadata, metadata);
        assert_inconsistent_same_kind!(versioned_legacy, versioned_with_metadata);
        assert_inconsistent_same_kind!(versioned_legacy, versioned_deletion);
        assert_inconsistent_same_kind!(versioned_with_metadata, versioned_deletion);
        // Test inconsistency with downcast.
        assert_inconsistent_downcast!(versioned_legacy, metadata);
        assert_inconsistent_downcast!(versioned_legacy, deletion_metadata);
        assert_inconsistent_downcast!(versioned_legacy, not_exists);
        assert_inconsistent_downcast!(versioned_with_metadata, legacy_metadata);
        assert_inconsistent_downcast!(versioned_with_metadata, deletion_metadata);
        assert_inconsistent_downcast!(versioned_with_metadata, not_exists);
        assert_inconsistent_downcast!(versioned_deletion, legacy_metadata);
        assert_inconsistent_downcast!(versioned_deletion, metadata);
        assert_inconsistent_downcast!(versioned_deletion, exists);
        assert_inconsistent_downcast!(metadata, not_exists);
        assert_inconsistent_downcast!(legacy_metadata, not_exists);
        assert_inconsistent_downcast!(deletion_metadata, exists);

        // Test that V is getting ignored in the comparison.
        assert_eq!(
            versioned_legacy,
            DataRead::Versioned(
                Err(StorageVersion),
                TriompheArc::new(ValueType::with_len_and_metadata(
                    10,
                    StateValueMetadata::none()
                )),
                None,
            )
        );
    }

    #[derive(Clone, Debug)]
    struct TestTransactionType {}

    impl Transaction for TestTransactionType {
        type Event = MockEvent;
        type Key = KeyType<u32>;
        type Tag = u32;
        type Value = ValueType;

        fn user_txn_bytes_len(&self) -> usize {
            0
        }
    }

    macro_rules! assert_update_incorrect {
        ($m:expr, $x:expr, $y:expr) => {{
            let original = $m.get(&$x).cloned().unwrap();
            match test_captured_reads!(update_entry, $m.entry($x), $y.clone()) {
                UpdateResult::IncorrectUse(m) => {
                    assert!(m.contains("of same kind"));
                },
                _ => unreachable!("asserting incorrect use"),
            };
            assert_some_eq!($m.get(&$x), &original);
        }};
    }

    macro_rules! assert_update_insufficient {
        ($m:expr, $x:expr, $y:expr) => {{
            let original = $m.get(&$x).cloned().unwrap();
            match test_captured_reads!(update_entry, $m.entry($x), $y.clone()) {
                UpdateResult::IncorrectUse(m) => {
                    assert!(m.contains("of higher kind"));
                },
                _ => unreachable!("asserting insufficient case"),
            };
            assert_some_eq!($m.get(&$x), &original);
        }};
    }

    macro_rules! assert_update_inconsistent {
        ($m:expr, $x:expr, $y:expr) => {{
            let original = $m.get(&$x).cloned().unwrap();

            assert_matches!(
                test_captured_reads!(update_entry, $m.entry($x), $y.clone()),
                UpdateResult::Inconsistency
            );
            assert_some_eq!($m.get(&$x), &original);
        }};
    }

    macro_rules! assert_insert {
        ($m:expr, $x:expr, $y:expr) => {{
            assert_matches!(
                test_captured_reads!(update_entry, $m.entry($x), $y.clone()),
                UpdateResult::Inserted
            );
            assert_some_eq!($m.get(&$x), &$y);
        }};
    }

    macro_rules! assert_update {
        ($m:expr, $x:expr, $y:expr) => {{
            assert_matches!(
                test_captured_reads!(update_entry, $m.entry($x), $y.clone()),
                UpdateResult::Updated
            );
            assert_some_eq!($m.get(&$x), &$y);
        }};
    }

    #[test_case(false)]
    #[test_case(true)]
    fn test_update_entry_metadata_and_size(incorrect_metadata_or_size: bool) {
        let mut map: HashMap<u32, DataRead<ValueType>> = HashMap::new();
        assert_none!(map.get(&0));

        let metadata = DataRead::Metadata(Some(raw_metadata(1)));
        let size = DataRead::ResourceSize(Some(42));
        let metadata_and_size = DataRead::MetadataAndResourceSize(Some(raw_metadata(1)), Some(42));
        let exists = DataRead::Exists(true);
        let not_exists = DataRead::Exists(false);

        assert_insert!(map, 0, metadata);
        assert_matches!(
            test_captured_reads!(update_entry, map.entry(0), size.clone()),
            UpdateResult::Updated
        );
        assert_some_eq!(map.get(&0), &metadata_and_size);
        assert_update_insufficient!(map, 0, metadata);
        assert_update_insufficient!(map, 0, size);
        assert_update_incorrect!(map, 0, metadata_and_size);
        assert_update_insufficient!(map, 0, exists);

        let correct_versioned = DataRead::Versioned(
            Ok((7, 0)),
            TriompheArc::new(ValueType::with_len_and_metadata(42, raw_metadata(1))),
            None,
        );
        assert_update!(map, 0, correct_versioned);

        assert_insert!(map, 1, size);
        assert_matches!(
            test_captured_reads!(update_entry, map.entry(1), metadata.clone()),
            UpdateResult::Updated
        );
        assert_some_eq!(map.get(&1), &metadata_and_size);
        assert_update_insufficient!(map, 1, metadata);
        assert_update_insufficient!(map, 1, size);
        assert_update_incorrect!(map, 1, metadata_and_size);
        assert_update_insufficient!(map, 1, not_exists);

        let incorrect_versioned = DataRead::Versioned(
            Ok((7, 0)),
            TriompheArc::new(ValueType::with_len_and_metadata(
                if incorrect_metadata_or_size { 42 } else { 2 },
                if incorrect_metadata_or_size {
                    raw_metadata(2)
                } else {
                    raw_metadata(1)
                },
            )),
            None,
        );
        assert_update_inconsistent!(map, 1, incorrect_versioned);
    }

    #[test]
    fn test_update_entry() {
        // Legacy state values do not have metadata.
        let versioned_legacy = DataRead::Versioned(
            Err(StorageVersion),
            TriompheArc::new(ValueType::with_len_and_metadata(
                1,
                StateValueMetadata::none(),
            )),
            None,
        );
        let versioned_deletion = DataRead::Versioned(
            Ok((5, 1)),
            TriompheArc::new(ValueType::with_len_and_metadata(
                0,
                StateValueMetadata::none(),
            )),
            None,
        );
        let versioned_with_metadata = DataRead::Versioned(
            Ok((7, 0)),
            TriompheArc::new(ValueType::with_len_and_metadata(2, raw_metadata(1))),
            None,
        );
        let deletion_metadata = DataRead::Metadata(None);
        let legacy_metadata = DataRead::Metadata(Some(StateValueMetadata::none()));
        let metadata = DataRead::Metadata(Some(raw_metadata(1)));
        let exists = DataRead::Exists(true);
        let not_exists = DataRead::Exists(false);

        let mut map: HashMap<u32, DataRead<ValueType>> = HashMap::new();
        assert_none!(map.get(&0));

        // Populate the empty entry.
        assert_insert!(map, 0, not_exists);
        // Update to the same data is not correct use.
        assert_update_incorrect!(map, 0, not_exists);
        // Incorrect use (<= kind provided than already captured) takes precedence
        // over inconsistency.
        assert_update_incorrect!(map, 0, exists);

        // Update to a consistent higher kind.
        assert_update!(map, 0, deletion_metadata);
        // Update w. consistent lower kind is insufficient.
        assert_update_insufficient!(map, 0, not_exists);

        // More of the above behavior, with different kinds.
        assert_update_incorrect!(map, 0, deletion_metadata);

        assert_update_insufficient!(map, 0, exists);
        assert_update_inconsistent!(map, 0, versioned_with_metadata);
        // Updated key 0 for the last time.
        assert_update!(map, 0, versioned_deletion);
        assert_update_insufficient!(map, 0, not_exists);
        assert_update_insufficient!(map, 0, legacy_metadata);
        assert_update_insufficient!(map, 0, metadata);
        assert_update_insufficient!(map, 0, deletion_metadata);
        assert_update_incorrect!(map, 0, versioned_legacy);

        assert_none!(map.get(&1));
        assert_insert!(map, 1, metadata);
        assert_update_incorrect!(map, 1, legacy_metadata);
        assert_update_inconsistent!(map, 1, versioned_legacy);
        assert_update_insufficient!(map, 1, exists);
        assert_update_inconsistent!(map, 1, versioned_deletion);
        assert_update_insufficient!(map, 1, not_exists);
        assert_update_incorrect!(map, 1, metadata);
        assert_update!(map, 1, versioned_with_metadata);
        assert_update_insufficient!(map, 1, metadata);
        assert_update_insufficient!(map, 1, not_exists);
        assert_update_insufficient!(map, 1, exists);
        assert_update_insufficient!(map, 1, legacy_metadata);
        assert_update_incorrect!(map, 1, versioned_deletion);
    }

    fn legacy_reads_by_kind() -> Vec<DataRead<ValueType>> {
        let exists = DataRead::Exists(true);
        let legacy_metadata = DataRead::Metadata(Some(StateValueMetadata::none()));
        let versioned_legacy = DataRead::Versioned(
            Err(StorageVersion),
            TriompheArc::new(ValueType::with_len_and_metadata(
                1,
                StateValueMetadata::none(),
            )),
            None,
        );
        vec![exists, legacy_metadata, versioned_legacy]
    }

    fn deletion_reads_by_kind() -> Vec<DataRead<ValueType>> {
        let versioned_deletion = DataRead::Versioned(
            Ok((5, 1)),
            TriompheArc::new(ValueType::with_len_and_metadata(
                0,
                StateValueMetadata::none(),
            )),
            None,
        );
        let deletion_metadata = DataRead::Metadata(None);
        let not_exists = DataRead::Exists(false);
        vec![not_exists, deletion_metadata, versioned_deletion]
    }

    fn with_metadata_reads_by_kind() -> Vec<DataRead<ValueType>> {
        let versioned_with_metadata = DataRead::Versioned(
            Ok((7, 0)),
            TriompheArc::new(ValueType::with_len_and_metadata(2, raw_metadata(1))),
            None,
        );
        let metadata = DataRead::Metadata(Some(raw_metadata(1)));
        let exists = DataRead::Exists(true);
        vec![exists, metadata, versioned_with_metadata]
    }

    macro_rules! assert_capture_get {
        ($x:expr, $k:expr, $mt:expr, $y:expr) => {{
            let read_kinds = vec![ReadKind::Exists, ReadKind::Metadata, ReadKind::Value];

            for i in 0..3 {
                if $mt.is_none() || i != 1 {
                    // Do not request metadata of group member.
                    assert_none!($x.get_by_kind(&$k, $mt.as_ref(), read_kinds[i].clone()));
                }
            }

            for i in 0..3 {
                assert_ok!($x.capture_read($k.clone(), $mt.clone(), $y[i].clone()));
                for j in 0..i {
                    if $mt.is_none() || j != 1 {
                        // Do not request metadata of group member
                        assert_some_eq!(
                            $x.get_by_kind(&$k, $mt.as_ref(), read_kinds[j].clone()),
                            $y[j]
                        );
                    }
                }
            }
        }};
    }

    #[test_case(false)]
    #[test_case(true)]
    fn capture_and_get_by_kind(use_tag: bool) {
        let mut captured_reads = test_captured_reads!(new);
        let legacy_reads = legacy_reads_by_kind();
        let deletion_reads = deletion_reads_by_kind();
        let with_metadata_reads = with_metadata_reads_by_kind();

        assert_capture_get!(
            captured_reads,
            KeyType::<u32>(10),
            use_tag.then_some(30),
            legacy_reads
        );
        assert_capture_get!(
            captured_reads,
            KeyType::<u32>(11),
            use_tag.then_some(30),
            deletion_reads
        );
        assert_capture_get!(
            captured_reads,
            KeyType::<u32>(15),
            use_tag.then_some(30),
            with_metadata_reads
        );
    }

    #[should_panic]
    #[test]
    fn metadata_for_group_member() {
        let captured_reads = test_captured_reads!(new);
        captured_reads.get_by_kind(&KeyType::<u32>(21), Some(&10), ReadKind::Metadata);
    }

    macro_rules! assert_incorrect_use {
        ($x:expr, $k:expr, $mt:expr, $y:expr) => {{
            assert!(!$x.incorrect_use);

            for i in 0..3 {
                assert_ok!($x.capture_read($k.clone(), $mt.clone(), $y[i].clone()));
                for j in 0..(i + 1) {
                    assert_err!($x.capture_read($k, $mt.clone(), $y[j].clone()));
                    assert!($x.incorrect_use);
                    $x.incorrect_use = false;
                }
            }
        }};
    }

    #[test_case(false)]
    #[test_case(true)]
    fn incorrect_use_flag(use_tag: bool) {
        let mut captured_reads = test_captured_reads!(new);
        let legacy_reads = legacy_reads_by_kind();
        let deletion_reads = deletion_reads_by_kind();
        let with_metadata_reads = with_metadata_reads_by_kind();

        let mixed_reads = [deletion_reads[0].clone(), with_metadata_reads[1].clone()];

        assert_incorrect_use!(
            captured_reads,
            KeyType::<u32>(10),
            use_tag.then_some(30),
            legacy_reads
        );
        assert_incorrect_use!(
            captured_reads,
            KeyType::<u32>(11),
            use_tag.then_some(30),
            deletion_reads
        );
        assert_incorrect_use!(
            captured_reads,
            KeyType::<u32>(15),
            use_tag.then_some(30),
            with_metadata_reads
        );

        // Test incorrect with with incompatible types.
        assert!(!captured_reads.incorrect_use);

        for i in 0..2 {
            let key = KeyType::<u32>(20 + i);
            assert_ok!(captured_reads.capture_read(
                key,
                use_tag.then_some(30),
                mixed_reads[i as usize].clone()
            ));
            for j in 0..(i + 1) {
                assert_err!(captured_reads.capture_read(
                    key,
                    use_tag.then_some(30),
                    mixed_reads[j as usize].clone()
                ));
                assert!(captured_reads.incorrect_use);
                captured_reads.incorrect_use = false;
            }
        }
    }

    #[test_case(false)]
    #[test_case(true)]
    fn speculative_failure_flag(use_tag: bool) {
        let mut captured_reads = test_captured_reads!(new);
        let versioned_legacy = DataRead::Versioned(
            Err(StorageVersion),
            TriompheArc::new(ValueType::with_len_and_metadata(
                1,
                StateValueMetadata::none(),
            )),
            None,
        );
        let metadata = DataRead::Metadata(Some(raw_metadata(1)));
        let deletion_metadata = DataRead::Metadata(None);
        let exists = DataRead::Exists(true);

        assert!(!captured_reads.non_delayed_field_speculative_failure);
        assert!(!captured_reads.delayed_field_speculative_failure);
        let key = KeyType::<u32>(20);
        assert_ok!(captured_reads.capture_read(key, use_tag.then_some(30), exists));
        assert_err!(captured_reads.capture_read(
            key,
            use_tag.then_some(30),
            deletion_metadata.clone()
        ));
        assert!(captured_reads.non_delayed_field_speculative_failure);
        assert!(!captured_reads.delayed_field_speculative_failure);

        let mvhashmap = MVHashMap::<KeyType<u32>, u32, _, DelayedFieldID>::new();

        captured_reads.incorrect_use = false;
        captured_reads.non_delayed_field_speculative_failure = false;
        captured_reads.delayed_field_speculative_failure = false;
        let key = KeyType::<u32>(21);
        assert_ok!(captured_reads.capture_read(key, use_tag.then_some(30), deletion_metadata));
        assert_err!(captured_reads.capture_read(
            key,
            use_tag.then_some(30),
            versioned_legacy.clone()
        ));
        assert!(captured_reads.non_delayed_field_speculative_failure);
        assert!(!captured_reads.validate_data_reads(mvhashmap.data(), 0));
        assert!(!captured_reads.validate_group_reads(mvhashmap.group_data(), 0));
        assert!(!captured_reads.delayed_field_speculative_failure);
        assert_ok_eq!(
            captured_reads.validate_delayed_field_reads(mvhashmap.delayed_fields(), 0),
            true
        );

        captured_reads.non_delayed_field_speculative_failure = false;
        captured_reads.delayed_field_speculative_failure = false;
        let key = KeyType::<u32>(22);
        assert_ok!(captured_reads.capture_read(key, use_tag.then_some(30), metadata));
        assert_err!(captured_reads.capture_read(key, use_tag.then_some(30), versioned_legacy));
        assert!(captured_reads.non_delayed_field_speculative_failure);
        assert!(!captured_reads.delayed_field_speculative_failure);

        let mut captured_reads = test_captured_reads!(new);
        captured_reads.non_delayed_field_speculative_failure = false;
        captured_reads.delayed_field_speculative_failure = false;
        captured_reads.mark_failure(true);
        assert!(!captured_reads.non_delayed_field_speculative_failure);
        assert!(captured_reads.validate_data_reads(mvhashmap.data(), 0));
        assert!(captured_reads.validate_group_reads(mvhashmap.group_data(), 0));
        assert!(captured_reads.delayed_field_speculative_failure);
        assert_ok_eq!(
            captured_reads.validate_delayed_field_reads(mvhashmap.delayed_fields(), 0),
            false
        );

        captured_reads.mark_failure(true);
        assert!(!captured_reads.non_delayed_field_speculative_failure);
        assert!(captured_reads.delayed_field_speculative_failure);

        captured_reads.delayed_field_speculative_failure = false;
        captured_reads.mark_failure(false);
        assert!(captured_reads.non_delayed_field_speculative_failure);
        assert!(!captured_reads.delayed_field_speculative_failure);
        captured_reads.mark_failure(true);
        assert!(captured_reads.non_delayed_field_speculative_failure);
        assert!(captured_reads.delayed_field_speculative_failure);
    }

    #[test]
    fn test_speculative_failure_for_module_reads() {
        let mut captured_reads = test_captured_reads!(new);
        let global_module_cache = GlobalModuleCache::empty();
        let per_block_module_cache = SyncModuleCache::empty();

        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));
        captured_reads.mark_failure(true);
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));
        captured_reads.mark_failure(false);
        assert!(!captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));
    }

    #[test]
    fn test_global_cache_module_reads() {
        let mut captured_reads = test_captured_reads!(new);
        let mut global_module_cache = GlobalModuleCache::empty();
        let per_block_module_cache = SyncModuleCache::empty();

        let module_0 = mock_verified_code(0, MockExtension::new(8));
        global_module_cache.insert(0, module_0.clone());
        captured_reads.capture_global_cache_read(0, module_0);

        let module_1 = mock_verified_code(1, MockExtension::new(8));
        global_module_cache.insert(1, module_1.clone());
        captured_reads.capture_global_cache_read(1, module_1);

        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));

        // Now, mark one of the entries in invalid. Validations should fail!
        global_module_cache.mark_overridden(&1);
        let valid = captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None,
        );
        assert!(!valid);

        // Without invalid module (and if it is not captured), validation should pass.
        assert!(global_module_cache.remove(&1));
        captured_reads.module_reads.remove(&1);
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));

        // Validation fails if we captured a cross-block module which does not exist anymore.
        assert!(global_module_cache.remove(&0));
        let valid = captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None,
        );
        assert!(!valid);
    }

    #[test]
    fn test_block_cache_module_reads_are_recorded() {
        let mut captured_reads = test_captured_reads!(new);
        let per_block_module_cache: SyncModuleCache<u32, _, MockVerifiedCode, _, _> =
            SyncModuleCache::empty();

        let a = mock_deserialized_code(0, MockExtension::new(8));
        per_block_module_cache
            .insert_deserialized_module(
                0,
                a.code().deserialized().as_ref().clone(),
                a.extension().clone(),
                Some(2),
            )
            .unwrap();
        captured_reads.capture_per_block_cache_read(0, Some((a, Some(2))));
        assert!(matches!(
            captured_reads.get_module_read(&0),
            CacheRead::Hit(Some(_))
        ));

        captured_reads.capture_per_block_cache_read(1, None);
        assert!(matches!(
            captured_reads.get_module_read(&1),
            CacheRead::Hit(None)
        ));

        assert!(matches!(
            captured_reads.get_module_read(&2),
            CacheRead::Miss
        ));
    }

    #[test]
    fn test_block_cache_module_reads() {
        let mut captured_reads = test_captured_reads!(new);
        let global_module_cache = GlobalModuleCache::empty();
        let per_block_module_cache = SyncModuleCache::empty();

        let a = mock_deserialized_code(0, MockExtension::new(8));
        per_block_module_cache
            .insert_deserialized_module(
                0,
                a.code().deserialized().as_ref().clone(),
                a.extension().clone(),
                Some(10),
            )
            .unwrap();
        captured_reads.capture_per_block_cache_read(0, Some((a, Some(10))));
        captured_reads.capture_per_block_cache_read(1, None);

        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));

        let b = mock_deserialized_code(1, MockExtension::new(8));
        per_block_module_cache
            .insert_deserialized_module(
                1,
                b.code().deserialized().as_ref().clone(),
                b.extension().clone(),
                Some(12),
            )
            .unwrap();

        // Entry did not exist before and now exists.
        let valid = captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None,
        );
        assert!(!valid);

        captured_reads.module_reads.remove(&1);
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));

        // Version has been republished, with a higher transaction index. Should fail validation.
        let a = mock_deserialized_code(0, MockExtension::new(8));
        per_block_module_cache
            .insert_deserialized_module(
                0,
                a.code().deserialized().as_ref().clone(),
                a.extension().clone(),
                Some(20),
            )
            .unwrap();

        let valid = captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None,
        );
        assert!(!valid);
    }

    #[test]
    fn test_global_and_block_cache_module_reads() {
        let mut captured_reads = test_captured_reads!(new);
        let mut global_module_cache = GlobalModuleCache::empty();
        let per_block_module_cache = SyncModuleCache::empty();

        // Module exists in global cache.
        let m = mock_verified_code(0, MockExtension::new(8));
        global_module_cache.insert(0, m.clone());
        captured_reads.capture_global_cache_read(0, m);
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));

        // Assume we republish this module: validation must fail.
        let a = mock_deserialized_code(100, MockExtension::new(8));
        global_module_cache.mark_overridden(&0);
        per_block_module_cache
            .insert_deserialized_module(
                0,
                a.code().deserialized().as_ref().clone(),
                a.extension().clone(),
                Some(10),
            )
            .unwrap();

        let valid = captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None,
        );
        assert!(!valid);

        // Assume we re-read the new correct version. Then validation should pass again.
        captured_reads.capture_per_block_cache_read(0, Some((a, Some(10))));
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));
        assert!(!global_module_cache.contains_not_overridden(&0));
    }

    #[test]
    fn test_validate_module_reads_with_maybe_updated_module_keys() {
        let mut captured_reads = test_captured_reads!(new);
        let mut global_module_cache = GlobalModuleCache::empty();
        let per_block_module_cache = SyncModuleCache::empty();

        // Set up multiple modules in captured reads
        let module_0 = mock_verified_code(0, MockExtension::new(8));
        let module_1 = mock_verified_code(1, MockExtension::new(8));
        let module_2 = mock_verified_code(2, MockExtension::new(8));
        let module_3 = mock_verified_code(3, MockExtension::new(8));

        global_module_cache.insert(0, module_0.clone());
        global_module_cache.insert(1, module_1.clone());
        global_module_cache.insert(2, module_2.clone());
        global_module_cache.insert(3, module_3.clone());

        captured_reads.capture_global_cache_read(0, module_0);
        captured_reads.capture_global_cache_read(1, module_1);
        captured_reads.capture_global_cache_read(2, module_2);
        captured_reads.capture_global_cache_read(3, module_3);

        // All modules should validate with None
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));

        // Test progressively growing BTreeSet - module_reads has 4 elements (0,1,2,3)
        let mut test_set = BTreeSet::new();
        for i in 0..6 {
            // Should pass when all modules are valid.
            assert!(captured_reads.validate_module_reads(
                &global_module_cache,
                &per_block_module_cache,
                Some(&test_set)
            ));
            test_set.insert(i);
        }

        // Now invalidate module 1 and test selective validation with progressive sets
        global_module_cache.mark_overridden(&1);

        // Should fail with None (validates all modules)
        assert!(!captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            None
        ));

        // Test specific cases to verify optimization branches
        // Case 1: Small set (size 2 < 4) - triggers first branch (iterate over BTreeSet)
        let small_set = BTreeSet::from([0, 2]); // Valid modules only
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            Some(&small_set)
        ));

        // Case 2: Large set (size 6 > 4) - triggers second branch (iterate over module_reads)
        let large_set = BTreeSet::from([0, 2, 3, 4, 5, 6]); // Valid captured modules + non-captured
        assert!(captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            Some(&large_set)
        ));

        // Case 3: Set with invalid module in small set (size 1 < 4)
        let invalid_small_set = BTreeSet::from([1]);
        assert!(!captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            Some(&invalid_small_set)
        ));

        // Case 4: Set with invalid module in large set (size 6 > 4)
        let invalid_large_set = BTreeSet::from([0, 1, 2, 3, 4, 5]);
        assert!(!captured_reads.validate_module_reads(
            &global_module_cache,
            &per_block_module_cache,
            Some(&invalid_large_set)
        ));
    }
}
