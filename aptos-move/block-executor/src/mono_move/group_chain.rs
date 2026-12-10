// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Resource groups assembled in post-commit materialization from the chain of
//! metadata entries at each group's own slot.
//!
//! Group members live in the data map under their own keys. A transaction that
//! writes members of a group also writes one metadata entry at the group's
//! slot, naming the members it changed. The slot's base entry holds the stored
//! group. A transaction's group is then the previous entry's view plus its own
//! changes, so nothing tracks which members a group has.

use crate::mono_move::MonoValue;
use aptos_infallible::Mutex;
use aptos_mvhashmap::{
    types::{MVDataError, MVDataOutput, TxnIndex, Version},
    versioned_data::VersionedData,
};
use aptos_types::error::{code_invariant_error, PanicError};
use bytes::Bytes;
use mono_move_aptos_transaction_executor::GroupView;
use mono_move_core::GroupSize;
use std::{
    fmt::Debug,
    hash::Hash,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, OnceLock,
    },
};

/// Whether a metadata entry's view of its group is available.
#[derive(Clone)]
enum GroupViewState {
    /// Not built yet.
    None,
    Built(Arc<GroupView>),
    /// Dropped once no post-commit reads it any more.
    Released,
}

/// One entry at a group's slot: the stored group, or one transaction's changes
/// to it.
pub struct GroupMetadata<K> {
    /// The keys of the members the transaction that wrote this entry changed.
    /// Their new values are that transaction's entries under these keys.
    /// Empty for the stored group.
    changes: Vec<K>,
    /// The group's size before these changes, as the transaction that wrote
    /// this entry read it.
    size_before: GroupSize,
    /// The group's size after these changes.
    size: GroupSize,
    /// The group's members after these changes. Built when the stored group is
    /// initialized, or once for a transaction's entry.
    current: Mutex<GroupViewState>,
    /// The post-commits that still read `current`: this transaction's own, and
    /// the next writer's, which builds on it. The view is released when both
    /// finished, as later writers stop at the next writer's view. Unused for
    /// the stored group, which is never released.
    pending_post_commits: AtomicU8,
    /// The group's members before these changes. Only set in sequential
    /// execution, where this entry replaces the previous one at the group's
    /// slot before it is materialized.
    before: OnceLock<Arc<GroupView>>,
}

impl<K> GroupMetadata<K> {
    /// The metadata for the group as storage holds it.
    pub(crate) fn from_storage(view: GroupView) -> Self {
        let size = view.size();
        Self {
            changes: vec![],
            size_before: size,
            size,
            current: Mutex::new(GroupViewState::Built(Arc::new(view))),
            pending_post_commits: AtomicU8::new(0),
            before: OnceLock::new(),
        }
    }

    /// The metadata for one transaction's changes to the group, which take its
    /// size from `size_before` to `size`.
    pub(crate) fn from_changes(changes: Vec<K>, size_before: GroupSize, size: GroupSize) -> Self {
        Self {
            changes,
            size_before,
            size,
            current: Mutex::new(GroupViewState::None),
            pending_post_commits: AtomicU8::new(2),
            before: OnceLock::new(),
        }
    }

    pub(crate) fn changes(&self) -> &[K] {
        &self.changes
    }

    pub(crate) fn size_before(&self) -> GroupSize {
        self.size_before
    }

    pub(crate) fn size(&self) -> GroupSize {
        self.size
    }

    /// Whether a transaction that read this entry would read the same from
    /// `other`. The only recorded read of a group's slot is of the group's
    /// size, so two entries of equal size look the same to every reader. A
    /// read of anything else at the slot needs this revisited.
    pub(crate) fn eq_for_readers(&self, other: &Self) -> bool {
        // Every field is listed, so a new one has to be classified here.
        let Self {
            changes: _,
            size_before: _,
            size,
            current: _,
            pending_post_commits: _,
            before: _,
        } = self;
        *size == other.size
    }

    /// Records the group's members before this entry's changes.
    pub(crate) fn set_before(&self, before: Arc<GroupView>) -> Result<(), PanicError> {
        self.before
            .set(before)
            .map_err(|_| code_invariant_error("Group metadata's before view was set twice"))
    }

    pub(crate) fn before(&self) -> Option<&Arc<GroupView>> {
        self.before.get()
    }

    /// The group's members after these changes, if built and not released.
    pub(crate) fn current(&self) -> Option<Arc<GroupView>> {
        match &*self.current.lock() {
            GroupViewState::Built(view) => Some(view.clone()),
            GroupViewState::None | GroupViewState::Released => None,
        }
    }

    /// This entry's view: `prev` with `changes` applied, each a member's key in
    /// the view and its new bytes, or [`None`] if it was deleted.
    pub(crate) fn build_view(
        &self,
        prev: &GroupView,
        changes: impl IntoIterator<Item = (Bytes, Option<Bytes>)>,
    ) -> Arc<GroupView> {
        let view = Arc::new(prev.with_changes(changes));
        let mut state = self.current.lock();
        match &*state {
            GroupViewState::None => {
                *state = GroupViewState::Built(view.clone());
                view
            },
            // Another worker built the same view meanwhile.
            GroupViewState::Built(built) => built.clone(),
            // No one reads a released view, so it is not stored again.
            GroupViewState::Released => view,
        }
    }

    /// Records that one of the post-commits reading this entry's view
    /// finished, and releases the view after the last one.
    fn finish_post_commit(&self) {
        // Execution reads the stored group, so its view is never released.
        if self.changes.is_empty() {
            return;
        }
        if self.pending_post_commits.fetch_sub(1, Ordering::AcqRel) == 1 {
            *self.current.lock() = GroupViewState::Released;
        }
    }
}

/// Runs the group part of the post-commit of `txn_idx`, which wrote `metadata`
/// at the group's slot. Returns the group's view just before `txn_idx` and the
/// view after its changes, building the views of the committed entries in
/// between that are not built yet.
///
/// `member_change` gives what a committed transaction wrote to a member: the
/// member's key in the view, and its new bytes or [`None`] if it was deleted.
///
/// Only called in post-commit, when every entry below `txn_idx` is committed.
pub(crate) fn post_commit_group_views<K: Hash + Clone + Debug + Eq + Send + Sync>(
    data: &VersionedData<K, MonoValue<K>>,
    group_key: &K,
    txn_idx: TxnIndex,
    metadata: &GroupMetadata<K>,
    member_change: impl Fn(&K, TxnIndex) -> Result<(Bytes, Option<Bytes>), PanicError>,
) -> Result<(Arc<GroupView>, Arc<GroupView>), PanicError> {
    let (mut prev, unbuilt) = unbuilt_metadata_before(data, group_key, txn_idx)?;
    for (writer_idx, unbuilt) in unbuilt {
        prev = build_committed_view(&unbuilt, &prev, writer_idx, &member_change)?;
    }
    let view = build_committed_view(metadata, &prev, txn_idx, &member_change)?;
    finish_group_post_commit(data, group_key, txn_idx, metadata)?;
    Ok((prev, view))
}

/// The view of `metadata`, which committed transaction `writer_idx` wrote,
/// built on top of `prev` unless it is built already.
fn build_committed_view<K>(
    metadata: &GroupMetadata<K>,
    prev: &GroupView,
    writer_idx: TxnIndex,
    member_change: impl Fn(&K, TxnIndex) -> Result<(Bytes, Option<Bytes>), PanicError>,
) -> Result<Arc<GroupView>, PanicError> {
    if let Some(view) = metadata.current() {
        return Ok(view);
    }
    let changes = metadata
        .changes()
        .iter()
        .map(|key| member_change(key, writer_idx))
        .collect::<Result<Vec<_>, PanicError>>()?;
    Ok(metadata.build_view(prev, changes))
}

/// The latest built view of the group before `txn_idx`, and the metadata
/// entries between it and `txn_idx` whose views are not built yet, lowest
/// first, each with the index of the transaction that wrote it.
///
/// Only called in post-commit by a transaction that wrote the group, when
/// every entry below `txn_idx` is committed.
#[allow(clippy::type_complexity)]
fn unbuilt_metadata_before<K: Hash + Clone + Debug + Eq + Send + Sync>(
    data: &VersionedData<K, MonoValue<K>>,
    group_key: &K,
    txn_idx: TxnIndex,
) -> Result<(Arc<GroupView>, Vec<(TxnIndex, Arc<GroupMetadata<K>>)>), PanicError> {
    let mut unbuilt: Vec<(TxnIndex, Arc<GroupMetadata<K>>)> = vec![];
    let mut idx = txn_idx;
    let view = 'walk: loop {
        let (version, metadata) = metadata_before(data, group_key, idx)?;
        let state = metadata.current.lock().clone();
        match state {
            GroupViewState::Built(view) => break view,
            // The next entry's post-commit finished, so that entry's view is
            // built, unless it was released too. The entry just below `txn_idx`
            // is only released after this transaction's post-commit, so
            // stepping back up ends at a built view.
            GroupViewState::Released => loop {
                let (_, next) = unbuilt.pop().ok_or_else(|| {
                    code_invariant_error(format!(
                        "Group {group_key:?} released the metadata below {txn_idx}"
                    ))
                })?;
                let next_state = next.current.lock().clone();
                match next_state {
                    GroupViewState::Built(view) => break 'walk view,
                    GroupViewState::Released => {},
                    GroupViewState::None => {
                        return Err(code_invariant_error(format!(
                            "Group {group_key:?} released metadata below an unbuilt entry"
                        )))
                    },
                }
            },
            GroupViewState::None => match version {
                Ok((writer_idx, _)) => {
                    unbuilt.push((writer_idx, metadata));
                    idx = writer_idx;
                },
                Err(_) => {
                    return Err(code_invariant_error(
                        "The stored group's metadata has no view",
                    ))
                },
            },
        }
    };
    unbuilt.reverse();
    Ok((view, unbuilt))
}

/// Records that the post-commit of `txn_idx`, which wrote `metadata` at the
/// group's slot, finished: it no longer reads its own view, nor the view of
/// the entry just below it.
fn finish_group_post_commit<K: Hash + Clone + Debug + Eq + Send + Sync>(
    data: &VersionedData<K, MonoValue<K>>,
    group_key: &K,
    txn_idx: TxnIndex,
    metadata: &GroupMetadata<K>,
) -> Result<(), PanicError> {
    metadata.finish_post_commit();
    metadata_before(data, group_key, txn_idx)?
        .1
        .finish_post_commit();
    Ok(())
}

/// Whether the group's size just before `idx` is still the size `metadata` was
/// built on.
pub(crate) fn validate_size_before<K: Hash + Clone + Debug + Eq + Send + Sync>(
    data: &VersionedData<K, MonoValue<K>>,
    group_key: &K,
    idx: TxnIndex,
    metadata: &GroupMetadata<K>,
) -> bool {
    match data.fetch_data_no_record(group_key, idx) {
        Ok(MVDataOutput::Versioned(_, MonoValue::GroupMetadata { group })) => {
            group.size() == metadata.size_before()
        },
        Ok(MVDataOutput::Versioned(_, MonoValue::Write { .. } | MonoValue::Deletion))
        | Err(MVDataError::Uninitialized | MVDataError::Dependency(_)) => false,
    }
}

/// The latest metadata entry at the group's slot below `idx`, with its
/// version.
///
/// Only called in post-commit, when every entry below `idx` is committed.
fn metadata_before<K: Hash + Clone + Debug + Eq + Send + Sync>(
    data: &VersionedData<K, MonoValue<K>>,
    group_key: &K,
    idx: TxnIndex,
) -> Result<(Version, Arc<GroupMetadata<K>>), PanicError> {
    match data.fetch_data_no_record(group_key, idx) {
        Ok(MVDataOutput::Versioned(version, MonoValue::GroupMetadata { group })) => {
            Ok((version, group))
        },
        Ok(MVDataOutput::Versioned(_, MonoValue::Write { .. } | MonoValue::Deletion)) => {
            Err(code_invariant_error(format!(
                "Group slot {group_key:?} holds a value that is not group metadata"
            )))
        },
        Err(MVDataError::Uninitialized) => Err(code_invariant_error(format!(
            "Group {group_key:?} was written before it was read"
        ))),
        Err(MVDataError::Dependency(dep_idx)) => Err(code_invariant_error(format!(
            "Group {group_key:?} has uncommitted metadata at {dep_idx} in post-commit"
        ))),
    }
}

/// The value transaction `writer_idx` wrote at `key`.
///
/// Only called in post-commit, when the writer's entries are committed.
pub(crate) fn committed_value<K: Hash + Clone + Debug + Eq + Send + Sync>(
    data: &VersionedData<K, MonoValue<K>>,
    key: &K,
    writer_idx: TxnIndex,
) -> Result<MonoValue<K>, PanicError> {
    match data.fetch_data_no_record(key, writer_idx + 1) {
        Ok(MVDataOutput::Versioned(Ok((idx, _)), value)) if idx == writer_idx => Ok(value),
        Ok(MVDataOutput::Versioned(_, _)) | Err(_) => Err(code_invariant_error(format!(
            "Transaction {writer_idx} has no committed write at {key:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_mvhashmap::MVHashMap;
    use move_vm_types::delayed_values::delayed_field_id::DelayedFieldID;

    fn tag(idx: TxnIndex) -> Bytes {
        Bytes::from(idx.to_le_bytes().to_vec())
    }

    /// Runs the post-commit of writer `txn_idx` the way materialization does,
    /// each writer adding a member keyed by its own index.
    fn post_commit(
        data: &VersionedData<u32, MonoValue<u32>>,
        txn_idx: TxnIndex,
        metadata: &GroupMetadata<u32>,
    ) -> Arc<GroupView> {
        post_commit_group_views(data, &0, txn_idx, metadata, |_, idx| {
            Ok((tag(idx), Some(tag(idx))))
        })
        .unwrap()
        .1
    }

    #[test]
    fn views_are_released_once_no_post_commit_reads_them() {
        let map = MVHashMap::<u32, (), MonoValue<u32>, DelayedFieldID>::new();
        let data = map.data();
        let stored = Arc::new(GroupMetadata::from_storage(GroupView::default()));
        data.set_base_value(
            0,
            MonoValue::GroupMetadata {
                group: stored.clone(),
            },
            |_, _| {},
        );
        let [first, second, third] = [1, 3, 5].map(|idx| {
            // Sizes are not under test here.
            let metadata = Arc::new(GroupMetadata::from_changes(
                vec![idx],
                GroupSize::default(),
                GroupSize::default(),
            ));
            data.write(0, idx, 0, MonoValue::GroupMetadata {
                group: metadata.clone(),
            })
            .unwrap();
            metadata
        });

        // Post-commits finish out of order: 1, then 5, then 3.
        post_commit(data, 1, &first);
        assert!(first.current().is_some());

        // 5 builds 3's view on the way. 3's post-commit has not finished, so
        // neither its view nor the one below it is released.
        let third_view = post_commit(data, 5, &third);
        assert!(first.current().is_some());
        let second_view = second.current().expect("5 built 3's view");

        // 3 finds its own view built and releases what no one reads any more.
        assert!(Arc::ptr_eq(&post_commit(data, 3, &second), &second_view));
        assert!(first.current().is_none());
        assert!(second.current().is_none());
        // The last writer's view and the stored group stay.
        assert!(Arc::ptr_eq(&third.current().unwrap(), &third_view));
        assert!(stored.current().is_some());
        assert_eq!(
            third_view.encode(),
            GroupView::new([1, 3, 5].map(|idx| (tag(idx), tag(idx)))).encode()
        );
    }
}
