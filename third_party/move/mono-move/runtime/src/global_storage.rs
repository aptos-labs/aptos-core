// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Per-transaction global-storage state.
//!
//! Tracks every resource a transaction touches in a [`ResourceReadWriteSet`]:
//! a map from [`InMemoryStorageKey`] to an [`Entry`], plus an undo journal and a
//! checkpoint stack for rollback.
//!
//! # The read-write set
//!
//! Each [`Entry`] contains:
//!
//! - `read` ([`StorageRead`]) — the value as seen at the start of the
//!   transaction, fetched from DB, Block-STM, or a test backend. Either
//!   `DoesNotExist` or `ExternalHeap`, where the latter points into an arena
//!   owned by the provider, not by this transaction.
//! - `write` ([`StorageWrite`]) — the pending modification, if any:
//!   `NotModified`, `Deleted` (moved out), or `LocalHeap` (the value now lives
//!   in this transaction's heap and may have been mutated).
//!
//! # Copy-on-write
//!
//! An immutable borrow can hand out the `ExternalHeap` pointer directly, with
//! no copy. A mutable borrow needs a value that is both owned by this
//! transaction's heap and current (see below), so the first mutable borrow of
//! an external or stale value deep-copies it into the local heap and records a
//! `LocalHeap` write. Later mutable borrows in the same checkpoint reuse that
//! copy.
//!
//! [`ResourceReadWriteSet::drop_unchanged_writes`] demotes every copy that
//! still equals its read. The fee pass,
//! [`ResourceReadWriteSet::record_fee_pass`], runs it and then records the
//! serialized size of each value still written and of each resource group
//! written, and the metadata of each written slot.
//! [`ResourceReadWriteSet::finalize_writes`] brings these up to date when the
//! session ends.
//!
//! # Checkpoints and the checkpoint counter
//!
//! Rather than snapshotting all state at each checkpoint, the set tags every
//! `LocalHeap`/`Deleted` write with the [`CheckpointCounter`] value current
//! when it was made. A new checkpoint just bumps the counter. A write tagged
//! with an older counter belongs to an earlier checkpoint's snapshot, so it
//! must be copied before being mutated again — otherwise rolling back to that
//! checkpoint would observe the later mutation. This is what makes a write
//! "current" (directly writable) versus "stale" (copy-on-write again).
//!
//! # Rollback journal
//!
//! Whenever a write overwrites a write from an older counter, the old write is
//! pushed to the undo `journal`. A [`Checkpoint`] records the journal length at
//! the time it was taken. `rollback(n)` replays journal entries backwards down
//! to the recorded length, restoring each resource's prior write. Allocations
//! that become unreachable are reclaimed by the next GC, not at rollback time.
//!
//! # GC interaction
//!
//! `LocalHeap` pointers are live roots: the GC scans and relocates them via
//! [`RootScanner`]. `ExternalHeap` pointers are owned by the provider and are
//! never relocated.

use crate::{
    error::{GlobalStorageOp, RuntimeError, RuntimeInvariantViolation},
    heap::RootScanner,
    invariant_violation,
    value_cmp::equals,
    value_conv::bcs::serialized_size,
};
use aptos_types::{
    on_chain_config::CurrentTimeMicroseconds, state_store::state_value::StateValueMetadata,
};
use hashbrown::{hash_map::EntryRef, HashMap};
use mono_move_core::{
    nominal_tag,
    storage::resource_provider::{InMemoryStorageKey, Version},
    types::InternedType,
    GroupSize, GroupSlot, LayoutProvider, ResourceProvider, SlotMetadataContext, StorageRead,
    VMResult,
};
use std::ptr::NonNull;

/// Counter incremented by every checkpoint. Used to tell whether a pending
/// write was made in the current checkpoint (and so is directly writable) or
/// in an older one (and so must be copied before mutation).
pub type CheckpointCounter = u64;

/// Represents a pending write to storage.
#[derive(Clone, Copy)]
pub enum StorageWrite {
    /// There is no write to this resource yet.
    NotModified,
    /// This resource has been moved out at the specified epoch.
    Deleted { epoch: CheckpointCounter },
    /// This resource has been copied into local transaction heap at the
    /// specified epoch. It may or may not be modified.
    LocalHeap {
        ptr: NonNull<u8>,
        epoch: CheckpointCounter,
    },
}

impl StorageWrite {
    /// Returns true if there is a possible modification made in the current
    /// epoch.
    fn is_at_epoch(&self, current_epoch: CheckpointCounter) -> bool {
        match self {
            StorageWrite::NotModified => false,
            StorageWrite::LocalHeap { epoch, .. } | StorageWrite::Deleted { epoch } => {
                *epoch == current_epoch
            },
        }
    }
}

/// What the fee pass computed for the state value an entry writes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum StateValueInfo {
    /// The fee pass computed nothing for this entry.
    #[default]
    NotComputed,
    /// The fee pass saw the value written, and computed this metadata for it.
    Computed(StateValueMetadata),
    /// The fee pass saw the value in storage deleted.
    Deleted,
}

/// How the fee pass sets the metadata of the slots it sees written.
pub(crate) enum StorageFeeMode<'a> {
    /// New and grown slots take deposits at these prices.
    Priced(&'a SlotMetadataContext),
    /// Nothing is charged. A new slot gets zero deposits, an existing slot
    /// keeps its metadata.
    Free,
}

impl StorageFeeMode<'_> {
    /// The metadata of the slot at `key` written with a value of `new_size`
    /// bytes. `old` is the slot's metadata and value size before the
    /// transaction, or [`None`] if the slot did not exist.
    fn written_metadata(
        &self,
        key: &InMemoryStorageKey,
        old: Option<(&StateValueMetadata, u64)>,
        new_size: u64,
        creation_time_usecs: u64,
    ) -> VMResult<StateValueMetadata> {
        Ok(match self {
            StorageFeeMode::Priced(ctx) => {
                ctx.written_metadata(old, new_size, state_key_size(key)?, creation_time_usecs)
            },
            StorageFeeMode::Free => match old {
                Some((metadata, _)) => metadata.clone(),
                None => StateValueMetadata::placeholder(&CurrentTimeMicroseconds {
                    microseconds: creation_time_usecs,
                }),
            },
        })
    }
}

/// An entry in the read-write set. Records a read of the value (before the
/// start of the transaction) and its modification (if any).
#[derive(Clone)]
pub struct Entry {
    pub read: StorageRead,
    pub write: StorageWrite,
    /// Size of the BCS encoding of the value `write` holds, as the last pass
    /// over the writes computed it. Final once the session ends, so only
    /// [`SessionEffects`] expose it.
    ///
    /// [`SessionEffects`]: crate::SessionEffects
    write_bcs_size: usize,
    /// What the fee pass computed for the slot. A write after the pass leaves
    /// it as is. A resource group member has no slot of its own, so its
    /// group carries the metadata.
    state_value_info: StateValueInfo,
    /// Extra metadata for this entry: the resource-group container this entry
    /// belongs to. [`None`] means this is not a resource group member. Used to
    /// place the write and to fetch the read from the right storage slot.
    pub group: Option<InternedType>,
}

/// A resource group whose members the transaction wrote. Its slots are final
/// when the session ends, so only [`SessionEffects`] expose them.
///
/// [`SessionEffects`]: crate::SessionEffects
#[derive(Clone, Default)]
pub struct GroupEntry {
    /// The keys of the members written.
    members: Vec<InMemoryStorageKey>,
    /// The group's slot before the transaction.
    slot_before: GroupSlot,
    /// The group's slot after the transaction's writes, with the metadata
    /// the fee pass computed for it. [`None`] if the written members' sizes
    /// do not add up to the size before.
    slot: Option<GroupSlot>,
}

impl GroupEntry {
    /// The keys of the members the transaction wrote.
    pub fn members(&self) -> &[InMemoryStorageKey] {
        &self.members
    }

    /// The group's slot before the transaction.
    pub fn slot_before(&self) -> &GroupSlot {
        &self.slot_before
    }

    /// The group's slot after the transaction's writes, or [`None`] if the
    /// written members' sizes do not add up to the size before, which only
    /// reads inconsistent with each other cause.
    pub fn slot(&self) -> Option<&GroupSlot> {
        self.slot.as_ref()
    }
}

/// The write an [`Entry`] contributes to the write set, by its `(read, write)`
/// pair.
pub enum WriteClass {
    /// Did not exist before, now does. Carries the value pointer to serialize,
    /// the size of its BCS encoding, and the metadata of its slot.
    Creation {
        ptr: NonNull<u8>,
        bcs_size: usize,
        metadata: StateValueMetadata,
    },
    /// Existed before, now modified. Carries the value pointer to serialize,
    /// the size of its BCS encoding, and the metadata of its slot.
    Modification {
        ptr: NonNull<u8>,
        bcs_size: usize,
        metadata: StateValueMetadata,
    },
    /// Existed before, now moved out. Carries the metadata the slot had.
    Deletion { metadata: StateValueMetadata },
}

/// Represents the state of data pointer in the map: owned by local allocation
/// with up-to-date epoch - writable and can be directly used for mutation or
/// needing a copy (if it is read-only or has an outdated epoch).
pub(crate) enum EntryPtr {
    /// This pointer lives in the local transaction heap and has the same epoch
    /// as the current epoch. Can be safely used for mutations.
    Writable(NonNull<u8>),
    /// This pointer is not in the local heap yet (read-only) or its epoch is
    /// below the current epoch. For mutations, this pointer needs to be
    /// copied.
    NonWritable(NonNull<u8>),
}

impl Entry {
    /// Returns true if the resource exists at the given key. Returns false if
    /// it does not or if it has been deleted.
    pub(crate) fn exists(&self) -> bool {
        match self.write {
            StorageWrite::NotModified => match self.read {
                StorageRead::DoesNotExist { .. } => false,
                StorageRead::ExternalHeap { .. } => true,
            },
            StorageWrite::Deleted { .. } => false,
            StorageWrite::LocalHeap { .. } => true,
        }
    }

    /// Classifies this entry's `(read, write)` into a [`WriteClass`], or
    /// [`None`] if it is not a write.
    pub fn write_class(&self) -> Option<WriteClass> {
        match self.write {
            StorageWrite::NotModified => None,
            StorageWrite::LocalHeap { ptr, .. } => {
                let bcs_size = self.write_bcs_size;
                // A slot the fee pass computed nothing for keeps the metadata
                // it has in storage.
                Some(match (&self.read, &self.state_value_info) {
                    (StorageRead::DoesNotExist { .. }, StateValueInfo::Computed(metadata)) => {
                        WriteClass::Creation {
                            ptr,
                            bcs_size,
                            metadata: metadata.clone(),
                        }
                    },
                    // A new resource group member has no slot of its own.
                    (
                        StorageRead::DoesNotExist { .. },
                        StateValueInfo::NotComputed | StateValueInfo::Deleted,
                    ) => WriteClass::Creation {
                        ptr,
                        bcs_size,
                        metadata: StateValueMetadata::none(),
                    },
                    (StorageRead::ExternalHeap { .. }, StateValueInfo::Computed(metadata))
                    | (
                        StorageRead::ExternalHeap { metadata, .. },
                        StateValueInfo::NotComputed | StateValueInfo::Deleted,
                    ) => WriteClass::Modification {
                        ptr,
                        bcs_size,
                        metadata: metadata.clone(),
                    },
                })
            },
            StorageWrite::Deleted { .. } => match &self.read {
                // Published and then removed in the same transaction: the
                // on-chain slot never existed, so this is not a write.
                StorageRead::DoesNotExist { .. } => None,
                StorageRead::ExternalHeap { metadata, .. } => Some(WriteClass::Deletion {
                    metadata: metadata.clone(),
                }),
            },
        }
    }

    /// Returns the pointer to the global value (whether local write or
    /// external read). Returns [`None`] if the resource does not exist
    /// (it was deleted or never existed).
    pub(crate) fn as_ptr(&self) -> Option<NonNull<u8>> {
        match self.write {
            StorageWrite::NotModified => match self.read {
                StorageRead::DoesNotExist { .. } => None,
                StorageRead::ExternalHeap { ptr, .. } => Some(ptr),
            },
            StorageWrite::Deleted { .. } => None,
            StorageWrite::LocalHeap { ptr, .. } => Some(ptr),
        }
    }

    /// Returns the pointer to the global value. Returns [`EntryPtr::Writable`]
    /// with the pointer value that can be safely mutated and is owned by local
    /// transaction heap and that was created in the current epoch. Returns
    /// [`EntryPtr::NonWritable`] if the pointer is not owned or has been
    /// created in earlier epoch: in this case value requires a deep copy.
    /// Returns [`None`] if resource does not exist or was deleted.
    pub(crate) fn as_ptr_mut(&self, current_epoch: CheckpointCounter) -> Option<EntryPtr> {
        match self.write {
            StorageWrite::NotModified => match self.read {
                StorageRead::DoesNotExist { .. } => None,
                StorageRead::ExternalHeap { ptr, .. } => Some(EntryPtr::NonWritable(ptr)),
            },
            StorageWrite::Deleted { .. } => None,
            StorageWrite::LocalHeap { ptr, epoch } => {
                if epoch == current_epoch {
                    Some(EntryPtr::Writable(ptr))
                } else {
                    Some(EntryPtr::NonWritable(ptr))
                }
            },
        }
    }
}

/// An entry in the undo journal that records old state of the resource: its
/// write, and what the fee pass computed for that write.
struct JournalEntry {
    key: InMemoryStorageKey,
    write: StorageWrite,
    write_bcs_size: usize,
    state_value_info: StateValueInfo,
}

/// A single checkpoint that snapshots the length of the undo journal at a
/// particular epoch. In order to roll back to some checkpoint it is enough
/// to re-apply writes from the log backwards until the chosen length.
struct Checkpoint {
    journal_len: usize,
    epoch: CheckpointCounter,
    /// The written resource groups as the fee pass left them. The journal
    /// does not cover them.
    //
    // A hash map for the same reasons as `ResourceReadWriteSet::entries`.
    #[cfg_attr(dylint_lib = "aptos_lints", allow(no_std_hash_map))]
    groups: HashMap<InMemoryStorageKey, GroupEntry>,
}

/// Per-transaction global storage state.
#[derive(Default)]
pub struct ResourceReadWriteSet {
    /// Reads and writes to the global storage.
    ///
    /// This is a hash map, so iteration order is non-deterministic. Both
    /// iteration APIs, [`Self::reads_unordered`] and [`Self::writes_unordered`],
    /// say so in their name, and every consumer either collects into an
    /// order-independent container or sorts before emitting:
    ///   - read-set validation (Block-STM) checks each entry independently;
    ///   - the write set is collected into a `BTreeMap` keyed by state key
    ///     before it becomes a `WriteSet`;
    ///   - aggregation (such as gas) must use a commutative combine.
    //
    // Kept as a hash map: `InMemoryStorageKey` holds an `InternedType` (an
    // arena pointer, not `Ord`), so a `BTreeMap` is not an option, and the
    // iteration above rules out `UnorderedMap`. hashbrown for `entry_ref`,
    // which only clones the key on a miss.
    #[cfg_attr(dylint_lib = "aptos_lints", allow(no_std_hash_map))]
    entries: HashMap<InMemoryStorageKey, Entry>,
    /// Each resource group this transaction wrote, by the group's own key.
    /// Collected by the fee pass and again when the session ends.
    //
    // A hash map for the same reasons as `entries`.
    #[cfg_attr(dylint_lib = "aptos_lints", allow(no_std_hash_map))]
    groups: HashMap<InMemoryStorageKey, GroupEntry>,
    /// Undo log of writes originating from older epochs. Used for rolling back
    /// to older checkpoints.
    journal: Vec<JournalEntry>,
    /// A list of saved checkpoints.
    checkpoints: Vec<Checkpoint>,
    /// Current epoch, incremented on every new checkpoint.
    current_epoch: CheckpointCounter,
}

impl ResourceReadWriteSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns true if the resource exists at the specified key.
    pub(crate) fn exists(
        &mut self,
        provider: &dyn ResourceProvider,
        key: &InMemoryStorageKey,
        group: Option<InternedType>,
    ) -> Result<bool, RuntimeError> {
        Ok(get_or_create_resource_entry(&mut self.entries, provider, key, group)?.exists())
    }

    /// Returns the pointer to the resource, or `None` if it does not exist or
    /// was deleted.
    pub(crate) fn read(
        &mut self,
        provider: &dyn ResourceProvider,
        key: &InMemoryStorageKey,
        group: Option<InternedType>,
    ) -> Result<Option<NonNull<u8>>, RuntimeError> {
        Ok(get_or_create_resource_entry(&mut self.entries, provider, key, group)?.as_ptr())
    }

    /// Returns the pointer to the resource. Returns an error if the resource
    /// does not exist or was deleted.
    pub(crate) fn borrow_global(
        &mut self,
        provider: &dyn ResourceProvider,
        key: &InMemoryStorageKey,
        group: Option<InternedType>,
    ) -> Result<NonNull<u8>, RuntimeError> {
        get_or_create_resource_entry(&mut self.entries, provider, key, group)?
            .as_ptr()
            .ok_or_else(|| RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::BorrowGlobal,
                addr: key.address(),
            })
    }

    /// First step when mutably borrowing a resource. Returns an error if the
    /// resource does not exist or was deleted.
    ///
    /// Returns the pointer to the data that currently exists, which may or may
    /// not be directly writable. If writable, caller can use it as is. If not
    /// writable, caller has to perform a **copy** of the value and update the
    /// map with the copied pointer via [`Self::commit_borrow_global_mut`].
    pub(crate) fn try_borrow_global_mut(
        &mut self,
        provider: &dyn ResourceProvider,
        key: &InMemoryStorageKey,
        group: Option<InternedType>,
    ) -> Result<EntryPtr, RuntimeError> {
        get_or_create_resource_entry(&mut self.entries, provider, key, group)?
            .as_ptr_mut(self.current_epoch)
            .ok_or_else(|| RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::BorrowGlobalMut,
                addr: key.address(),
            })
    }

    /// Second step when mutably borrowing a resource. Only used for pointers
    /// that are not writable (i.e, not owned by the current transaction's heap
    /// or originating from older epoch). The caller must have performed a deep
    /// copy of data, allocating it in the local heap, and passed that pointer
    /// back to the map. Records the older write in the journal for reverts.
    ///
    /// ## Panics
    ///
    /// [`Self::try_borrow_global_mut`] ensures that entry exists in the map.
    /// If this condition is violated, panics.
    pub(crate) fn commit_borrow_global_mut(&mut self, key: &InMemoryStorageKey, ptr: NonNull<u8>) {
        let entry = self
            .entries
            .get_mut(key)
            .expect("Entry must exist after mutable borrow attempt");
        let old_write = std::mem::replace(&mut entry.write, StorageWrite::LocalHeap {
            ptr,
            epoch: self.current_epoch,
        });
        self.record_write_to_journal(key, old_write);
    }

    /// Records a write of a resource at the given key. Returns an error if
    /// the resource already exists.
    ///
    /// ## Invariants
    ///
    /// - The pointer is owned by this transaction's heap.
    /// - The read is also recorded for the entry (with is previous state).
    pub(crate) fn move_to(
        &mut self,
        provider: &dyn ResourceProvider,
        key: &InMemoryStorageKey,
        group: Option<InternedType>,
        ptr: NonNull<u8>,
    ) -> Result<(), RuntimeError> {
        let entry = get_or_create_resource_entry(&mut self.entries, provider, key, group)?;
        if entry.exists() {
            return Err(RuntimeError::ResourceAlreadyExists {
                addr: key.address(),
            });
        }
        let old_write = std::mem::replace(&mut entry.write, StorageWrite::LocalHeap {
            ptr,
            epoch: self.current_epoch,
        });
        self.record_write_to_journal(key, old_write);
        Ok(())
    }

    /// First step when moving the resource out of storage. Returns an error if
    /// the resource does not exist or was already deleted.
    ///
    /// Returns the pointer to the data that currently exists, which may or may
    /// not be directly writable. If writable, caller can use it as is. If not
    /// writable, caller has to perform a **copy** of the value and update the
    /// map via [`Self::commit_move_from`].
    pub(crate) fn try_move_from(
        &mut self,
        provider: &dyn ResourceProvider,
        key: &InMemoryStorageKey,
        group: Option<InternedType>,
    ) -> Result<EntryPtr, RuntimeError> {
        let entry = get_or_create_resource_entry(&mut self.entries, provider, key, group)?;
        let ptr = entry.as_ptr_mut(self.current_epoch).ok_or_else(|| {
            RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::MoveFrom,
                addr: key.address(),
            }
        })?;

        // If writable, it is same epoch. So no need to record anything in the
        // journal.
        if matches!(ptr, EntryPtr::Writable(..)) {
            entry.write = StorageWrite::Deleted {
                epoch: self.current_epoch,
            };
        }
        Ok(ptr)
    }

    /// Second step when moving the resource out of global storage. Only used
    /// for pointers that are not writable (i.e, not owned by the current
    /// transaction's heap or originating from older epoch). The caller must
    /// have performed a deep copy of data, allocating it in the local heap.
    /// Records the older write in the journal for reverts.
    ///
    /// ## Panics
    ///
    /// [`Self::try_move_from`] ensures that entry exists in the map.
    /// If this condition is violated, panics.
    pub(crate) fn commit_move_from(&mut self, key: &InMemoryStorageKey) {
        let entry = self
            .entries
            .get_mut(key)
            .expect("Entry must exist after move_from attempt");
        let old_write = std::mem::replace(&mut entry.write, StorageWrite::Deleted {
            epoch: self.current_epoch,
        });
        self.record_write_to_journal(key, old_write);
    }

    /// Returns the current epoch.
    pub fn current_epoch(&self) -> CheckpointCounter {
        self.current_epoch
    }

    /// Returns the number of saved checkpoints.
    pub fn checkpoint_depth(&self) -> usize {
        self.checkpoints.len()
    }

    /// Returns the number of entries in the journal (undo log).
    pub fn journal_len(&self) -> usize {
        self.journal.len()
    }

    /// Yields each entry that is a write, with its [`WriteClass`] and the
    /// resource-group container it belongs to (or [`None`] for an own slot).
    /// The sizes and metadata are final once the session ended. Callers must
    /// sort before emitting.
    pub(crate) fn writes_unordered(
        &self,
    ) -> impl Iterator<Item = (&InMemoryStorageKey, WriteClass, Option<InternedType>)> {
        self.entries
            .iter()
            .filter_map(|(key, entry)| entry.write_class().map(|class| (key, class, entry.group)))
    }

    /// Demotes to `NotModified` every local copy that still equals the value
    /// it was copied from, so a mutable borrow that changed nothing is not a
    /// write.
    ///
    /// A rollback may follow: the journal holds the write each demoted copy
    /// replaced, and a write after the demotion is journaled again.
    ///
    /// TODO(correctness): a comparison failure has to be an invariant violation
    /// and has to happen on every node, or replays diverge. Audit the `equals`
    /// error paths and make the ones that are not unreachable.
    ///
    /// # Safety
    ///
    /// Every entry's pointers hold initialized values of the type at its key.
    pub(crate) unsafe fn drop_unchanged_writes<T: LayoutProvider + ?Sized>(
        &mut self,
        layouts: &T,
    ) -> VMResult<()> {
        for (key, entry) in self.entries.iter_mut() {
            let (
                &StorageRead::ExternalHeap { ptr: read, .. },
                StorageWrite::LocalHeap { ptr: write, .. },
            ) = (&entry.read, entry.write)
            else {
                continue;
            };
            // SAFETY: forwarded from this function's contract.
            if unsafe { equals(layouts, read.as_ptr(), write.as_ptr(), key.value_ty()) }? {
                entry.write = StorageWrite::NotModified;
            }
        }
        Ok(())
    }

    /// Records, for each resource group this transaction wrote, the members it
    /// wrote.
    fn collect_written_groups(&mut self) {
        self.groups.clear();
        for (key, entry) in &self.entries {
            if let (Some(group_ty), Some(_)) = (entry.group, entry.write_class()) {
                self.groups
                    .entry(InMemoryStorageKey::resource_group(key.address(), group_ty))
                    .or_default()
                    .members
                    .push(key.clone());
            }
        }
    }

    /// The fee pass. Decides which entries are writes, then records the size
    /// of the BCS encoding of every written value and, under `mode`, the
    /// metadata of every written slot, with `creation_time_usecs` for the
    /// slots created. For every written resource group, records its slot
    /// before and after its writes, as `provider` serves the slot before.
    ///
    /// Each run recomputes everything, so it can run again after more writes.
    /// A rollback restores what the run before the checkpoint recorded.
    ///
    /// TODO(metering): only the metadata is computed. Take the prices and the
    /// write limits from the gas schedule, charge IO gas, compute the fee and
    /// the refund and take them from the gas budget, and pass both to the
    /// epilogue. When the budget does not cover the fee, the caller discards
    /// the transaction after the prologue and rolls back after the payload.
    /// Two cases to handle then. First, if the epilogue fails and the payload
    /// rolls back, the retry must not reuse the fee statement from before the
    /// rollback, or a refund is paid for a deletion that was undone. Second,
    /// the pass reads the slot of every written group, but Block-STM only
    /// validates that read for groups still written at the end, so a read
    /// that led to a rollback is never validated.
    ///
    /// TODO(security): the entries are walked in hash order, so which error
    /// is returned first differs between nodes when two writes fail. The
    /// error becomes the transaction's status. Make the order deterministic,
    /// or map every failure of the pass to one status.
    ///
    /// TODO(correctness): a payload can write a closure whose captured layout
    /// exceeds V1's bounds. Serializing it fails here. V1 fails the payload
    /// with `VALUE_SERIALIZATION_ERROR`, so map this error to that status. A
    /// closure over a function that is not persistent cannot reach a write,
    /// since the verifier gives it no `store`, so that case should be an
    /// invariant violation here. The `bcs` natives must keep aborting on it,
    /// as in V1.
    ///
    /// # Safety
    ///
    /// Every entry's pointers hold initialized values of the type at its key.
    pub(crate) unsafe fn record_fee_pass<T: LayoutProvider + ?Sized>(
        &mut self,
        layouts: &T,
        provider: &dyn ResourceProvider,
        mode: StorageFeeMode<'_>,
        creation_time_usecs: u64,
    ) -> VMResult<()> {
        // SAFETY: forwarded from this function's contract.
        unsafe { self.drop_unchanged_writes(layouts) }?;
        // SAFETY: forwarded from this function's contract.
        unsafe { self.compute_state_value_infos(layouts, provider, mode, creation_time_usecs) }
    }

    /// The fee pass without its first step: every entry that is a write stays
    /// one.
    ///
    /// # Safety
    ///
    /// Every entry's pointers hold initialized values of the type at its key.
    pub(crate) unsafe fn compute_state_value_infos<T: LayoutProvider + ?Sized>(
        &mut self,
        layouts: &T,
        provider: &dyn ResourceProvider,
        mode: StorageFeeMode<'_>,
        creation_time_usecs: u64,
    ) -> VMResult<()> {
        for (key, entry) in self.entries.iter_mut() {
            // SAFETY: forwarded from this function's contract.
            entry.write_bcs_size = unsafe { written_size(layouts, key, entry.write) }?;
            let new_size = entry.write_bcs_size as u64;
            entry.state_value_info = match (&entry.read, entry.write, entry.group) {
                // A group member's write is part of the write to its group's
                // slot.
                (_, _, Some(_))
                | (_, StorageWrite::NotModified, None)
                | (StorageRead::DoesNotExist { .. }, StorageWrite::Deleted { .. }, None) => {
                    StateValueInfo::NotComputed
                },
                (StorageRead::DoesNotExist { .. }, StorageWrite::LocalHeap { .. }, None) => {
                    StateValueInfo::Computed(mode.written_metadata(
                        key,
                        None,
                        new_size,
                        creation_time_usecs,
                    )?)
                },
                (
                    StorageRead::ExternalHeap {
                        metadata, bcs_size, ..
                    },
                    StorageWrite::LocalHeap { .. },
                    None,
                ) => StateValueInfo::Computed(mode.written_metadata(
                    key,
                    Some((metadata, *bcs_size as u64)),
                    new_size,
                    creation_time_usecs,
                )?),
                (StorageRead::ExternalHeap { .. }, StorageWrite::Deleted { .. }, None) => {
                    StateValueInfo::Deleted
                },
            };
        }
        self.collect_written_groups();
        for (group_key, group) in self.groups.iter_mut() {
            group.slot_before = provider.get_resource_group_slot(group_key)?;
            let Some(size) =
                group_size_after_writes(&self.entries, group.slot_before.size(), &group.members)?
            else {
                group.slot = None;
                continue;
            };
            group.slot = Some(match size.bcs_size() as u64 {
                0 => GroupSlot::absent(),
                new_size => {
                    let old = group
                        .slot_before
                        .metadata()
                        .map(|metadata| (metadata, group.slot_before.size().bcs_size() as u64));
                    GroupSlot::stored(
                        size,
                        mode.written_metadata(group_key, old, new_size, creation_time_usecs)?,
                    )
                },
            });
        }
        Ok(())
    }

    /// Ends a session that ran the fee pass: records the final size of every
    /// written value and of every written resource group. A slot written after
    /// the fee pass keeps the metadata the pass computed for it, or the
    /// metadata it has in storage if the pass computed none.
    ///
    /// Fails if a slot exists that did not exist when the fee pass ran: the
    /// pass takes the deposit for a new slot, and refunds a deleted one.
    ///
    /// TODO(perf): the writes the fee pass saw are compared and sized twice.
    ///
    /// # Safety
    ///
    /// Every entry's pointers hold initialized values of the type at its key.
    pub(crate) unsafe fn finalize_writes<T: LayoutProvider + ?Sized>(
        &mut self,
        layouts: &T,
        provider: &dyn ResourceProvider,
    ) -> VMResult<()> {
        for (key, entry) in self.entries.iter_mut() {
            // SAFETY: forwarded from this function's contract.
            entry.write_bcs_size = unsafe { written_size(layouts, key, entry.write) }?;
            if entry.group.is_some() || !entry.exists() {
                continue;
            }
            // The value exists, whether or not it is still a write.
            match (&entry.state_value_info, &entry.read) {
                (StateValueInfo::Computed(_), _)
                | (StateValueInfo::NotComputed, StorageRead::ExternalHeap { .. }) => {},
                (StateValueInfo::Deleted, _)
                | (StateValueInfo::NotComputed, StorageRead::DoesNotExist { .. }) => {
                    invariant_violation!(SlotCreatedAfterFeePass)
                },
            }
        }

        // The hash map is `Self::groups`; see the rationale there.
        #[cfg_attr(dylint_lib = "aptos_lints", allow(no_std_hash_map))]
        let computed_groups = std::mem::take(&mut self.groups);
        self.collect_written_groups();
        for (group_key, computed) in &computed_groups {
            // A group with no member written is as it is in storage.
            let deleted_by_fee_pass = computed.slot_before.metadata().is_some()
                && computed
                    .slot
                    .as_ref()
                    .is_some_and(|slot| slot.metadata().is_none());
            if deleted_by_fee_pass && !self.groups.contains_key(group_key) {
                invariant_violation!(SlotCreatedAfterFeePass);
            }
        }
        for (group_key, group) in self.groups.iter_mut() {
            let computed = computed_groups.get(group_key);
            group.slot_before = match computed {
                Some(computed) => computed.slot_before.clone(),
                None => provider.get_resource_group_slot(group_key)?,
            };
            // A group the fee pass did not see written is as it is in storage.
            let slot_after_fee_pass = match computed {
                Some(computed) => computed.slot.as_ref(),
                None => Some(&group.slot_before),
            };
            let size =
                group_size_after_writes(&self.entries, group.slot_before.size(), &group.members)?;
            let (Some(slot_after_fee_pass), Some(size)) = (slot_after_fee_pass, size) else {
                group.slot = None;
                continue;
            };
            group.slot = Some(match (size.bcs_size(), slot_after_fee_pass.metadata()) {
                (0, _) => GroupSlot::absent(),
                (_, Some(metadata)) => GroupSlot::stored(size, metadata.clone()),
                (_, None) => invariant_violation!(SlotCreatedAfterFeePass),
            });
        }
        Ok(())
    }

    /// Drops every write, keeping the reads. Nothing in the set points into
    /// the session heap afterwards.
    pub(crate) fn clear_writes(&mut self) {
        for entry in self.entries.values_mut() {
            entry.write = StorageWrite::NotModified;
            entry.write_bcs_size = 0;
            entry.state_value_info = StateValueInfo::NotComputed;
        }
        self.groups.clear();
        self.journal.clear();
        self.checkpoints.clear();
        self.current_epoch = 0;
    }

    /// Yields each resource group this transaction wrote, by the group's own
    /// key. Final once the session ended. Callers must not depend on the
    /// order.
    pub(crate) fn written_groups_unordered(
        &self,
    ) -> impl Iterator<Item = (&InMemoryStorageKey, &GroupEntry)> {
        self.groups.iter()
    }

    /// The resource group at `group_key`, if the transaction wrote it. Exact
    /// once the session ended, like [`Self::written_groups_unordered`].
    pub(crate) fn written_group(&self, group_key: &InMemoryStorageKey) -> Option<&GroupEntry> {
        self.groups.get(group_key)
    }

    /// Yields every key the transaction read, with the version it observed and
    /// the resource-group container it was read from ([`None`] for an own slot).
    ///
    /// Every entry carries a read: an entry is only created by fetching from the
    /// provider, and neither rollback nor any later write ever clears one.
    pub fn reads_unordered(
        &self,
    ) -> impl Iterator<Item = (&InMemoryStorageKey, Version, Option<InternedType>)> {
        self.entries
            .iter()
            .map(|(key, entry)| (key, entry.read.version(), entry.group))
    }

    /// Save the current state and advance the epoch. A subsequent roll back
    /// can return here.
    pub fn checkpoint(&mut self) {
        self.checkpoints.push(Checkpoint {
            journal_len: self.journal.len(),
            epoch: self.current_epoch,
            groups: self.groups.clone(),
        });
        self.current_epoch = self
            .current_epoch
            .checked_add(1)
            .expect("Checkpoint counter must never overflow");
    }

    /// Undoes the given number of checkpoints.
    ///
    /// Note: allocations that became unreachable are eventually reclaimed by
    /// the next GC.
    pub fn rollback(&mut self, n: usize) -> VMResult<()> {
        if n == 0 {
            return Ok(());
        }
        if n > self.checkpoints.len() {
            invariant_violation!(RollbackUnderflow {
                requested: n,
                available: self.checkpoints.len(),
            });
        }

        let target = self
            .checkpoints
            .drain(self.checkpoints.len() - n..)
            .next()
            .expect("There must be at least one checkpoint");
        self.current_epoch = target.epoch;

        // Walk the journal top-down to the saved length, applying each entry
        // from the undo log.
        for restored_entry in self.journal.drain(target.journal_len..).rev() {
            let curr_entry = self
                .entries
                .get_mut(&restored_entry.key)
                .expect("Journal entry always has a corresponding read/write-set entry");
            curr_entry.write = restored_entry.write;
            curr_entry.write_bcs_size = restored_entry.write_bcs_size;
            curr_entry.state_value_info = restored_entry.state_value_info;
        }
        self.groups = target.groups;
        Ok(())
    }

    /// Relocate every working-map / journal `LocalHeap` pointer via
    /// the GC's [`RootScanner`]. Called from `gc_collect` alongside
    /// the call-stack and pinned-root scans.
    pub(crate) fn scan(&mut self, scanner: &mut RootScanner<'_>) {
        for write in self
            .entries
            .values_mut()
            .map(|e| &mut e.write)
            .chain(self.journal.iter_mut().map(|e| &mut e.write))
        {
            if let StorageWrite::LocalHeap { ptr, .. } = write {
                // `LocalHeap` pointers always live in the local heap
                // by construction, so `relocate` returns `Some` here.
                if let Some(relocated) = scanner.relocate(ptr.as_ptr()) {
                    // SAFETY: `gc_copy_object` never produces a null
                    // pointer.
                    *ptr = unsafe { NonNull::new_unchecked(relocated) };
                }
            }
        }
    }

    /// Records old write in the journal (so the new write can be reverted to
    /// the old one) if:
    ///   - previous write does not exist, or
    ///   - previous write was made in a different (older) epoch.
    fn record_write_to_journal(&mut self, key: &InMemoryStorageKey, write: StorageWrite) {
        if !write.is_at_epoch(self.current_epoch) {
            let entry = self
                .entries
                .get(key)
                .expect("A journaled write always has a read/write-set entry");
            self.journal.push(JournalEntry {
                key: key.clone(),
                write,
                write_bcs_size: entry.write_bcs_size,
                state_value_info: entry.state_value_info.clone(),
            });
        }
    }
}

/// The size of the BCS encoding of the value `write` holds at `key`. Zero if
/// it holds none.
///
/// # Safety
///
/// A `LocalHeap` pointer holds an initialized value of the type at `key`.
unsafe fn written_size<T: LayoutProvider + ?Sized>(
    layouts: &T,
    key: &InMemoryStorageKey,
    write: StorageWrite,
) -> VMResult<usize> {
    match write {
        // SAFETY: forwarded from this function's contract.
        StorageWrite::LocalHeap { ptr, .. } => unsafe {
            serialized_size(layouts, ptr.as_ptr(), key.value_ty())
        },
        StorageWrite::NotModified | StorageWrite::Deleted { .. } => Ok(0),
    }
}

/// The size of the state key of the slot at `key`.
//
// TODO(perf): materialization builds the state key again.
fn state_key_size(key: &InMemoryStorageKey) -> VMResult<u64> {
    match key.as_state_key() {
        Ok(state_key) => Ok(state_key.size() as u64),
        Err(err) => invariant_violation!(Unreachable(format!(
            "written slot has no state key: {err:#}"
        ))),
    }
}

/// The size of a group of size `size` once the writes to `members` apply:
/// each member's size as read is counted out, and its size as written is
/// counted in. [`None`] if the sizes do not add up.
// The hash map is `ResourceReadWriteSet::entries`; see the rationale there.
#[cfg_attr(dylint_lib = "aptos_lints", allow(no_std_hash_map))]
fn group_size_after_writes(
    entries: &HashMap<InMemoryStorageKey, Entry>,
    mut size: GroupSize,
    members: &[InMemoryStorageKey],
) -> VMResult<Option<GroupSize>> {
    for key in members {
        let Some(entry) = entries.get(key) else {
            invariant_violation!(Unreachable(format!(
                "group member at {} has no entry",
                key.address()
            )));
        };
        let tag_len = match nominal_tag(key.value_ty()).map(|tag| bcs::serialized_size(&tag)) {
            Ok(Ok(tag_len)) => tag_len,
            Ok(Err(err)) => invariant_violation!(Unreachable(format!(
                "failed to size a group member's tag: {err}"
            ))),
            Err(err) => {
                invariant_violation!(Unreachable(format!("group member has no tag: {err:#}")))
            },
        };
        let written = match entry.write_class() {
            Some(
                WriteClass::Creation { bcs_size, .. } | WriteClass::Modification { bcs_size, .. },
            ) => Some(bcs_size),
            Some(WriteClass::Deletion { .. }) | None => None,
        };
        if size
            .replace_member(tag_len, entry.read.bcs_size(), written)
            .is_none()
        {
            return Ok(None);
        }
    }
    Ok(Some(size))
}

/// Looks up the resource entry, materializing it as a read and recording in
/// the read-set.
// The hash map is `ResourceReadWriteSet::entries`; see the rationale there.
#[cfg_attr(dylint_lib = "aptos_lints", allow(no_std_hash_map))]
fn get_or_create_resource_entry<'a>(
    entries: &'a mut HashMap<InMemoryStorageKey, Entry>,
    provider: &dyn ResourceProvider,
    key: &InMemoryStorageKey,
    group: Option<InternedType>,
) -> Result<&'a mut Entry, RuntimeError> {
    match entries.entry_ref(key) {
        EntryRef::Occupied(entry) => {
            // The write set places a write by the group recorded on the entry,
            // so a key that resolved to two different groups would silently
            // write to the wrong slot.
            if entry.get().group != group {
                return Err(RuntimeError::InvariantViolation(
                    RuntimeInvariantViolation::Unreachable(format!(
                        "resource at {} was read both inside and outside a resource group",
                        key.address()
                    )),
                ));
            }
            Ok(entry.into_mut())
        },
        EntryRef::Vacant(entry) => {
            let read = provider.get_resource(key, group)?;
            Ok(entry.insert(Entry {
                read,
                write: StorageWrite::NotModified,
                write_bcs_size: 0,
                state_value_info: StateValueInfo::NotComputed,
                group,
            }))
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{heap::Heap, write_object_header};
    use aptos_types::on_chain_config::CurrentTimeMicroseconds;
    use mono_move_alloc::GlobalArenaPtr;
    use mono_move_core::{
        intern_type_tag, native::TableHandle, storage::resource_provider::ResourceProviderError,
        types::Type, DescriptorId, ReadPin, ValueLayoutTable, OBJECT_HEADER_SIZE,
    };
    use mono_move_global_context::GlobalContext;
    use move_core_types::{
        account_address::AccountAddress,
        identifier::Identifier,
        language_storage::{StructTag, TypeTag},
    };
    use shared_dsa::UnorderedMap;
    use std::sync::Arc;

    // An `InternedType` is just an arena pointer; a `'static` node gives a
    // stable, cheap one without standing up an interner. Two distinct types let
    // us check that keys discriminate on type, not only address.
    static TY_A: Type = Type::U64;
    static TY_B: Type = Type::Bool;
    // A type parameter has no reserved layout, so a comparison on it fails.
    static TY_C: Type = Type::TypeParam { idx: 0 };

    fn addr(n: u8) -> AccountAddress {
        let mut bytes = [0u8; AccountAddress::LENGTH];
        bytes[AccountAddress::LENGTH - 1] = n;
        AccountAddress::new(bytes)
    }

    fn key_a(n: u8) -> InMemoryStorageKey {
        InMemoryStorageKey::Resource {
            address: addr(n),
            ty: GlobalArenaPtr::from_static(&TY_A),
        }
    }

    fn key_b(n: u8) -> InMemoryStorageKey {
        InMemoryStorageKey::Resource {
            address: addr(n),
            ty: GlobalArenaPtr::from_static(&TY_B),
        }
    }

    fn key_c(n: u8) -> InMemoryStorageKey {
        InMemoryStorageKey::Resource {
            address: addr(n),
            ty: GlobalArenaPtr::from_static(&TY_C),
        }
    }

    // The map only stores and compares these pointers, never reading through
    // them, so any distinct non-null address works. Real allocation rather than
    // an integer cast, which `-Zmiri-strict-provenance` rejects.
    fn fake_ptr(n: usize) -> NonNull<u8> {
        static BACKING: std::sync::OnceLock<Box<[u8]>> = std::sync::OnceLock::new();
        let backing = BACKING.get_or_init(|| vec![0u8; 0x10000].into_boxed_slice());
        assert!(n < backing.len(), "fake_ptr index out of range");
        // SAFETY: `n` is within the backing allocation, as just asserted.
        let ptr = unsafe { backing.as_ptr().add(n) as *mut u8 };
        NonNull::new(ptr).expect("non-null")
    }

    // The tests only store and compare read pointers, never dereferencing them,
    // so a zero-sized stand-in keeps each external read's value graph nominally
    // alive without a real heap.
    struct TestPin;
    impl ReadPin for TestPin {}

    fn ext_read(ptr: NonNull<u8>) -> StorageRead {
        sized_ext_read(ptr, 0)
    }

    fn sized_ext_read(ptr: NonNull<u8>, bcs_size: usize) -> StorageRead {
        StorageRead::ExternalHeap {
            ptr,
            bcs_size,
            metadata: StateValueMetadata::none(),
            version: None,
            pin: Arc::new(TestPin),
        }
    }

    fn dne() -> StorageRead {
        StorageRead::DoesNotExist { version: None }
    }

    /// Minimal in-crate provider: keys present here are external (committed)
    /// resources; everything else does not exist.
    #[derive(Default)]
    struct Provider {
        external: UnorderedMap<InMemoryStorageKey, NonNull<u8>>,
        group_slots: UnorderedMap<InMemoryStorageKey, GroupSlot>,
    }

    impl Provider {
        fn empty() -> Self {
            Self::default()
        }

        fn with(key: &InMemoryStorageKey, ptr: NonNull<u8>) -> Self {
            let mut external = UnorderedMap::new();
            external.insert(key.clone(), ptr);
            Self {
                external,
                ..Self::default()
            }
        }

        fn with_group_slot(group_key: &InMemoryStorageKey, slot: GroupSlot) -> Self {
            let mut group_slots = UnorderedMap::new();
            group_slots.insert(group_key.clone(), slot);
            Self {
                group_slots,
                ..Self::default()
            }
        }
    }

    impl ResourceProvider for Provider {
        fn get_resource(
            &self,
            key: &InMemoryStorageKey,
            _group: Option<InternedType>,
        ) -> Result<StorageRead, ResourceProviderError> {
            Ok(match self.external.get(key) {
                Some(&ptr) => ext_read(ptr),
                None => dne(),
            })
        }

        fn get_resource_group_slot(
            &self,
            group_key: &InMemoryStorageKey,
        ) -> Result<GroupSlot, ResourceProviderError> {
            Ok(self.group_slots.get(group_key).cloned().unwrap_or_default())
        }
    }

    fn entry(read: StorageRead, write: StorageWrite) -> Entry {
        Entry {
            read,
            write,
            write_bcs_size: 0,
            state_value_info: StateValueInfo::NotComputed,
            group: None,
        }
    }

    // -- Entry state machine --------------------------------------------------

    #[test]
    fn exists_reflects_read_and_write_state() {
        let p = fake_ptr(0x10);
        // An unmodified entry follows its read.
        assert!(!entry(dne(), StorageWrite::NotModified).exists());
        assert!(entry(ext_read(p), StorageWrite::NotModified).exists());
        // A local write means present, regardless of the read.
        assert!(entry(dne(), StorageWrite::LocalHeap { ptr: p, epoch: 0 }).exists());
        // Deletion shadows any read.
        assert!(!entry(ext_read(p), StorageWrite::Deleted { epoch: 0 }).exists());
    }

    #[test]
    fn as_ptr_is_zero_copy_for_external_and_none_when_absent() {
        let ext = fake_ptr(0x20);
        let local = fake_ptr(0x21);
        // An external read hands back the provider's pointer unchanged — the
        // zero-copy read path.
        assert_eq!(
            entry(ext_read(ext), StorageWrite::NotModified).as_ptr(),
            Some(ext)
        );
        assert_eq!(
            entry(dne(), StorageWrite::LocalHeap {
                ptr: local,
                epoch: 0
            })
            .as_ptr(),
            Some(local)
        );
        assert_eq!(entry(dne(), StorageWrite::NotModified).as_ptr(), None);
        assert_eq!(
            entry(ext_read(ext), StorageWrite::Deleted { epoch: 0 }).as_ptr(),
            None
        );
    }

    #[test]
    fn as_ptr_mut_writability_tracks_ownership_and_epoch() {
        let ext = fake_ptr(0x30);
        let local = fake_ptr(0x31);
        // An external read is never directly writable — it needs a copy.
        assert!(matches!(
            entry(ext_read(ext), StorageWrite::NotModified).as_ptr_mut(0),
            Some(EntryPtr::NonWritable(p)) if p == ext
        ));
        // A local write in the current epoch is writable in place.
        assert!(matches!(
            entry(
                dne(),
                StorageWrite::LocalHeap { ptr: local, epoch: 5 }
            )
            .as_ptr_mut(5),
            Some(EntryPtr::Writable(p)) if p == local
        ));
        // A local write from an older epoch needs a copy.
        assert!(matches!(
            entry(
                dne(),
                StorageWrite::LocalHeap { ptr: local, epoch: 4 }
            )
            .as_ptr_mut(5),
            Some(EntryPtr::NonWritable(p)) if p == local
        ));
        // Deleted / absent have no pointer.
        assert!(entry(dne(), StorageWrite::Deleted { epoch: 0 })
            .as_ptr_mut(0)
            .is_none());
        assert!(entry(dne(), StorageWrite::NotModified)
            .as_ptr_mut(0)
            .is_none());
    }

    // -- Map operations over the provider ------------------------------------

    #[test]
    fn exists_over_provider() {
        let k = key_a(1);
        assert!(!ResourceReadWriteSet::new()
            .exists(&Provider::empty(), &k, None)
            .unwrap());
        assert!(ResourceReadWriteSet::new()
            .exists(&Provider::with(&k, fake_ptr(0x40)), &k, None)
            .unwrap());
    }

    #[test]
    fn keys_discriminate_on_type_at_the_same_address() {
        // Same address, different resource type — distinct keys.
        let ka = key_a(1);
        let kb = key_b(1);
        let provider = Provider::with(&ka, fake_ptr(0x41));
        let mut rws = ResourceReadWriteSet::new();
        assert!(rws.exists(&provider, &ka, None).unwrap());
        assert!(!rws.exists(&provider, &kb, None).unwrap());
    }

    #[test]
    fn borrow_global_external_is_zero_copy() {
        let k = key_a(1);
        let ptr = fake_ptr(0x42);
        // The borrow returns the provider's pointer directly — no local copy.
        assert_eq!(
            ResourceReadWriteSet::new()
                .borrow_global(&Provider::with(&k, ptr), &k, None)
                .unwrap(),
            ptr
        );
    }

    #[test]
    fn borrow_global_missing_aborts() {
        let k = key_a(1);
        assert!(matches!(
            ResourceReadWriteSet::new().borrow_global(&Provider::empty(), &k, None),
            Err(RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::BorrowGlobal,
                ..
            })
        ));
    }

    #[test]
    fn try_borrow_global_mut_over_each_state() {
        let k = key_a(1);
        // Missing -> abort.
        assert!(matches!(
            ResourceReadWriteSet::new().try_borrow_global_mut(&Provider::empty(), &k, None),
            Err(RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::BorrowGlobalMut,
                ..
            })
        ));
        // External -> non-writable (copy required).
        let ext = fake_ptr(0x50);
        assert!(matches!(
            ResourceReadWriteSet::new().try_borrow_global_mut(&Provider::with(&k, ext), &k, None),
            Ok(EntryPtr::NonWritable(p)) if p == ext
        ));
        // Local same-epoch -> writable in place.
        let local = fake_ptr(0x51);
        let mut rws = ResourceReadWriteSet::new();
        rws.move_to(&Provider::empty(), &k, None, local).unwrap();
        assert!(matches!(
            rws.try_borrow_global_mut(&Provider::empty(), &k, None),
            Ok(EntryPtr::Writable(p)) if p == local
        ));
    }

    #[test]
    fn borrow_global_mut_copies_external_once_then_reuses_in_epoch() {
        // The first mutable borrow of an external resource is non-writable (the
        // caller copies into the local heap and commits). A second borrow in the
        // same epoch is writable and reuses that copy — no second copy.
        let k = key_a(1);
        let ext = fake_ptr(0xE0);
        let provider = Provider::with(&k, ext);
        let mut rws = ResourceReadWriteSet::new();

        assert!(matches!(
            rws.try_borrow_global_mut(&provider, &k, None),
            Ok(EntryPtr::NonWritable(p)) if p == ext
        ));
        let local = fake_ptr(0xE1);
        rws.commit_borrow_global_mut(&k, local);
        assert!(matches!(
            rws.try_borrow_global_mut(&provider, &k, None),
            Ok(EntryPtr::Writable(p)) if p == local
        ));
    }

    #[test]
    fn groups_collect_only_written_members() {
        // Any interned type stands in for the group's container type.
        static GROUP_TY: Type = Type::U8;
        let group = GlobalArenaPtr::from_static(&GROUP_TY);
        let provider = Provider::empty();
        let mut rws = ResourceReadWriteSet::new();
        // At address 1, one member is only read and another is published.
        rws.exists(&provider, &key_a(1), Some(group)).unwrap();
        rws.move_to(&provider, &key_b(1), Some(group), fake_ptr(0x70))
            .unwrap();
        // At address 2, the group is only read.
        rws.exists(&provider, &key_a(2), Some(group)).unwrap();

        rws.collect_written_groups();
        let groups = rws
            .written_groups_unordered()
            .map(|(group_key, group)| (group_key.clone(), group.members().to_vec()))
            .collect::<Vec<_>>();
        assert_eq!(groups, vec![(
            InMemoryStorageKey::resource_group(addr(1), group),
            vec![key_b(1)]
        )]);
    }

    #[test]
    fn move_to_publishes_and_rejects_duplicates() {
        let k = key_a(1);
        let mut rws = ResourceReadWriteSet::new();
        rws.move_to(&Provider::empty(), &k, None, fake_ptr(0x60))
            .unwrap();
        assert!(rws.exists(&Provider::empty(), &k, None).unwrap());
        // Re-publishing over the just-written local resource aborts.
        assert!(matches!(
            rws.move_to(&Provider::empty(), &k, None, fake_ptr(0x61)),
            Err(RuntimeError::ResourceAlreadyExists { .. })
        ));
        // Publishing over a committed/external resource aborts too — the
        // ExternalHeap-already-exists branch the differential harness can't
        // reach (no committed state across calls).
        assert!(matches!(
            ResourceReadWriteSet::new().move_to(
                &Provider::with(&k, fake_ptr(0x62)),
                &k,
                None,
                fake_ptr(0x63)
            ),
            Err(RuntimeError::ResourceAlreadyExists { .. })
        ));
    }

    #[test]
    fn move_from_external_requires_copy_then_marks_deleted() {
        let k = key_a(1);
        let ext = fake_ptr(0x70);
        let provider = Provider::with(&k, ext);
        let mut rws = ResourceReadWriteSet::new();
        // External is non-writable: the caller must deep-copy.
        assert!(matches!(
            rws.try_move_from(&provider, &k, None),
            Ok(EntryPtr::NonWritable(p)) if p == ext
        ));
        // The move is not finalized until commit — the resource still exists.
        assert!(rws.exists(&provider, &k, None).unwrap());
        rws.commit_move_from(&k);
        // Now it is gone: exists is false and a borrow aborts.
        assert!(!rws.exists(&provider, &k, None).unwrap());
        assert!(matches!(
            rws.borrow_global(&provider, &k, None),
            Err(RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::BorrowGlobal,
                ..
            })
        ));
    }

    #[test]
    fn move_from_local_is_writable_and_deletes_in_place() {
        let k = key_a(1);
        let local = fake_ptr(0x71);
        let mut rws = ResourceReadWriteSet::new();
        rws.move_to(&Provider::empty(), &k, None, local).unwrap();
        // A same-epoch local value is writable; try_move_from deletes it right
        // away, no commit needed.
        assert!(matches!(
            rws.try_move_from(&Provider::empty(), &k, None),
            Ok(EntryPtr::Writable(p)) if p == local
        ));
        assert!(!rws.exists(&Provider::empty(), &k, None).unwrap());
    }

    #[test]
    fn move_from_missing_aborts() {
        let k = key_a(1);
        assert!(matches!(
            ResourceReadWriteSet::new().try_move_from(&Provider::empty(), &k, None),
            Err(RuntimeError::ResourceDoesNotExist {
                op: GlobalStorageOp::MoveFrom,
                ..
            })
        ));
    }

    // -- Checkpoints / rollback ----------------------------------------------

    #[test]
    fn checkpoint_advances_epoch_and_depth() {
        let mut rws = ResourceReadWriteSet::new();
        assert_eq!((rws.current_epoch(), rws.checkpoint_depth()), (0, 0));
        rws.checkpoint();
        assert_eq!((rws.current_epoch(), rws.checkpoint_depth()), (1, 1));
    }

    #[test]
    fn rollback_zero_is_noop() {
        let mut rws = ResourceReadWriteSet::new();
        rws.checkpoint();
        rws.rollback(0).unwrap();
        assert_eq!((rws.current_epoch(), rws.checkpoint_depth()), (1, 1));
    }

    #[test]
    fn rollback_more_than_depth_aborts() {
        let mut rws = ResourceReadWriteSet::new();
        rws.checkpoint();
        assert!(rws.rollback(2).is_err());
    }

    #[test]
    fn rollback_undoes_a_publish_made_after_the_checkpoint() {
        let k = key_a(1);
        let mut rws = ResourceReadWriteSet::new();
        rws.checkpoint();
        rws.move_to(&Provider::empty(), &k, None, fake_ptr(0x80))
            .unwrap();
        assert!(rws.exists(&Provider::empty(), &k, None).unwrap());
        rws.rollback(1).unwrap();
        assert!(!rws.exists(&Provider::empty(), &k, None).unwrap());
    }

    #[test]
    fn rollback_restores_to_deleted_not_absent() {
        // Design-doc case: an external resource is moved out, then after a
        // checkpoint re-published. Rolling back must restore the Deleted write,
        // not the original present state.
        let k = key_a(1);
        let provider = Provider::with(&k, fake_ptr(0x90));
        let mut rws = ResourceReadWriteSet::new();

        let _ = rws.try_move_from(&provider, &k, None).unwrap();
        rws.commit_move_from(&k);
        assert!(!rws.exists(&provider, &k, None).unwrap());

        rws.checkpoint();
        rws.move_to(&provider, &k, None, fake_ptr(0x91)).unwrap();
        assert!(rws.exists(&provider, &k, None).unwrap());

        rws.rollback(1).unwrap();
        assert!(!rws.exists(&provider, &k, None).unwrap());
    }

    #[test]
    fn journal_grows_once_per_epoch_for_repeated_mutations() {
        let k = key_a(1);
        let provider = Provider::with(&k, fake_ptr(0xA0));
        let mut rws = ResourceReadWriteSet::new();

        // First mutation of an external resource records its pre-txn state.
        let _ = rws.try_move_from(&provider, &k, None).unwrap();
        rws.commit_move_from(&k);
        assert_eq!(rws.journal_len(), 1);

        // A second mutation in the same epoch does not grow the journal — the
        // pre-epoch state is already saved.
        rws.move_to(&provider, &k, None, fake_ptr(0xA1)).unwrap();
        assert_eq!(rws.journal_len(), 1);
    }

    #[test]
    fn rollback_n_collapses_multiple_checkpoints() {
        let k = key_a(1);
        let mut rws = ResourceReadWriteSet::new();
        rws.checkpoint();
        rws.checkpoint();
        rws.move_to(&Provider::empty(), &k, None, fake_ptr(0xB0))
            .unwrap();
        assert_eq!(rws.checkpoint_depth(), 2);
        rws.rollback(2).unwrap();
        assert_eq!((rws.current_epoch(), rws.checkpoint_depth()), (0, 0));
        assert!(!rws.exists(&Provider::empty(), &k, None).unwrap());
    }

    #[test]
    fn journal_grows_for_first_mutation_each_epoch() {
        let k = key_a(1);
        let provider = Provider::with(&k, fake_ptr(0xC0));
        let mut rws = ResourceReadWriteSet::new();

        // First mutable borrow of the external resource: copy + commit records
        // the pre-txn state.
        let _ = rws.try_borrow_global_mut(&provider, &k, None).unwrap();
        rws.commit_borrow_global_mut(&k, fake_ptr(0xC1));
        assert_eq!(rws.journal_len(), 1);

        // The first mutation in a new epoch journals again — the local write is
        // now from an older epoch.
        rws.checkpoint();
        let _ = rws.try_borrow_global_mut(&provider, &k, None).unwrap();
        rws.commit_borrow_global_mut(&k, fake_ptr(0xC2));
        assert_eq!(rws.journal_len(), 2);
    }

    #[test]
    fn rollback_then_remutate_journals_again() {
        let k = key_a(1);
        let provider = Provider::with(&k, fake_ptr(0xD0));
        let mut rws = ResourceReadWriteSet::new();

        rws.checkpoint();
        let _ = rws.try_borrow_global_mut(&provider, &k, None).unwrap();
        rws.commit_borrow_global_mut(&k, fake_ptr(0xD1));
        assert_eq!(rws.journal_len(), 1);

        rws.rollback(1).unwrap();
        assert_eq!(rws.journal_len(), 0);

        // After rollback the entry is back to its pre-mutation state, so the
        // next mutable borrow journals again.
        let _ = rws.try_borrow_global_mut(&provider, &k, None).unwrap();
        rws.commit_borrow_global_mut(&k, fake_ptr(0xD2));
        assert_eq!(rws.journal_len(), 1);
    }

    // -- Write classification -------------------------------------------------

    /// Unlike `fake_ptr`, this points at a value a comparison can read.
    fn u64_ptr(slot: &u64) -> NonNull<u8> {
        NonNull::from(slot).cast()
    }

    fn class_of(read: StorageRead, write: StorageWrite) -> Option<WriteClass> {
        entry(read, write).write_class()
    }

    #[test]
    fn write_class_covers_the_read_write_matrix() {
        let ext = || ext_read(fake_ptr(0x10));
        let local = || StorageWrite::LocalHeap {
            ptr: fake_ptr(0x11),
            epoch: 0,
        };
        let deleted = || StorageWrite::Deleted { epoch: 0 };

        // Untouched / read-only: no write.
        assert!(class_of(dne(), StorageWrite::NotModified).is_none());
        assert!(class_of(ext(), StorageWrite::NotModified).is_none());
        // Published this txn -> Creation.
        assert!(matches!(
            class_of(dne(), local()),
            Some(WriteClass::Creation { .. })
        ));
        // Pre-existing + local write -> Modification.
        assert!(matches!(
            class_of(ext(), local()),
            Some(WriteClass::Modification { .. })
        ));
        // Pre-existing + deleted -> Deletion.
        assert!(matches!(
            class_of(ext(), deleted()),
            Some(WriteClass::Deletion { .. })
        ));
        // Published then removed within the txn: net no-op, not a write.
        assert!(class_of(dne(), deleted()).is_none());
    }

    /// Borrows `key` mutably over a stored `before`, commits `copy` as the
    /// local value, prunes, and returns how many writes survive.
    fn writes_after_pruning(key: &InMemoryStorageKey, before: &u64, copy: &u64) -> VMResult<usize> {
        let provider = Provider::with(key, u64_ptr(before));
        let mut rws = ResourceReadWriteSet::new();
        let _ = rws.try_borrow_global_mut(&provider, key, None).unwrap();
        rws.commit_borrow_global_mut(key, u64_ptr(copy));

        let layouts = ValueLayoutTable::new();
        // SAFETY: both pointers hold a live `u64`. For a key whose type has no
        // layout the comparison fails before either is read.
        unsafe { rws.drop_unchanged_writes(&layouts) }?;
        Ok(rws.writes_unordered().count())
    }

    #[test]
    fn pruning_drops_a_local_copy_equal_to_the_read() {
        assert_eq!(writes_after_pruning(&key_a(1), &7, &7).unwrap(), 0);
        assert_eq!(writes_after_pruning(&key_a(1), &7, &8).unwrap(), 1);
    }

    #[test]
    fn pruning_leaves_creations_and_deletions_alone() {
        let value = 7u64;
        let mut rws = ResourceReadWriteSet::new();
        rws.entries.insert(
            key_a(1),
            entry(dne(), StorageWrite::LocalHeap {
                ptr: u64_ptr(&value),
                epoch: 0,
            }),
        );
        rws.entries.insert(
            key_a(2),
            entry(ext_read(u64_ptr(&value)), StorageWrite::Deleted {
                epoch: 0,
            }),
        );

        let layouts = ValueLayoutTable::new();
        // SAFETY: every pointer holds a live `u64`, which is `TY_A`.
        unsafe { rws.drop_unchanged_writes(&layouts) }.unwrap();
        assert_eq!(rws.writes_unordered().count(), 2);
    }

    // -- Fee pass --------------------------------------------------------------

    const PRICES: SlotMetadataContext = SlotMetadataContext {
        slot_deposit_price: 1000,
        byte_deposit_price: 3,
    };

    /// A table item, which has a state key whatever its value type.
    fn item(n: u8) -> InMemoryStorageKey {
        InMemoryStorageKey::table_item(
            TableHandle::new(addr(n)),
            Box::new([n]),
            GlobalArenaPtr::from_static(&TY_A),
        )
    }

    fn key_size(key: &InMemoryStorageKey) -> u64 {
        key.as_state_key().unwrap().size() as u64
    }

    fn metadata(slot_deposit: u64, bytes_deposit: u64, microseconds: u64) -> StateValueMetadata {
        StateValueMetadata::new(slot_deposit, bytes_deposit, &CurrentTimeMicroseconds {
            microseconds,
        })
    }

    /// A read of a stored `u64`.
    fn stored(value: &u64, metadata: StateValueMetadata) -> StorageRead {
        StorageRead::ExternalHeap {
            ptr: u64_ptr(value),
            bcs_size: 8,
            metadata,
            version: None,
            pin: Arc::new(TestPin),
        }
    }

    /// A set whose entries are reads, with nothing written.
    fn read_only(
        reads: impl IntoIterator<Item = (InMemoryStorageKey, StorageRead)>,
    ) -> ResourceReadWriteSet {
        let mut rws = ResourceReadWriteSet::new();
        for (key, read) in reads {
            rws.entries
                .insert(key, entry(read, StorageWrite::NotModified));
        }
        rws
    }

    /// Writes `value` at `key` through a mutable borrow.
    fn write(rws: &mut ResourceReadWriteSet, key: &InMemoryStorageKey, value: &u64) {
        let _ = rws
            .try_borrow_global_mut(&Provider::empty(), key, None)
            .unwrap();
        rws.commit_borrow_global_mut(key, u64_ptr(value));
    }

    fn publish(rws: &mut ResourceReadWriteSet, key: &InMemoryStorageKey, value: &u64) {
        rws.move_to(&Provider::empty(), key, None, u64_ptr(value))
            .unwrap();
    }

    fn remove(rws: &mut ResourceReadWriteSet, key: &InMemoryStorageKey) {
        let _ = rws.try_move_from(&Provider::empty(), key, None).unwrap();
        rws.commit_move_from(key);
    }

    // SAFETY (for the three helpers below): every pointer the tests store
    // holds a live `u64`, which is `TY_A`.
    fn fee_pass(rws: &mut ResourceReadWriteSet, mode: StorageFeeMode<'_>) {
        unsafe { rws.record_fee_pass(&ValueLayoutTable::new(), &Provider::empty(), mode, 9) }
            .unwrap();
    }

    fn priced_fee_pass(rws: &mut ResourceReadWriteSet) {
        fee_pass(rws, StorageFeeMode::Priced(&PRICES));
    }

    /// Ends the session as `finish` does after a fee pass.
    fn finalize(rws: &mut ResourceReadWriteSet) -> VMResult<()> {
        let layouts = ValueLayoutTable::new();
        unsafe { rws.drop_unchanged_writes(&layouts) }?;
        unsafe { rws.finalize_writes(&layouts, &Provider::empty()) }
    }

    fn info(rws: &ResourceReadWriteSet, key: &InMemoryStorageKey) -> StateValueInfo {
        rws.entries[key].state_value_info.clone()
    }

    fn class(rws: &ResourceReadWriteSet, key: &InMemoryStorageKey) -> Option<WriteClass> {
        rws.entries[key].write_class()
    }

    #[test]
    fn fee_pass_computes_metadata_for_every_write_class() {
        let (old, new) = (7u64, 8u64);
        let stored_metadata = metadata(100, 50, 5);
        let [created, modified, without_metadata, deleted, unchanged] = [1, 2, 3, 4, 5].map(item);
        let written = || {
            let mut rws = read_only([
                (created.clone(), dne()),
                (modified.clone(), stored(&old, stored_metadata.clone())),
                (
                    without_metadata.clone(),
                    stored(&old, StateValueMetadata::none()),
                ),
                (deleted.clone(), stored(&old, stored_metadata.clone())),
                (unchanged.clone(), stored(&old, stored_metadata.clone())),
            ]);
            publish(&mut rws, &created, &new);
            write(&mut rws, &modified, &new);
            write(&mut rws, &without_metadata, &new);
            remove(&mut rws, &deleted);
            write(&mut rws, &unchanged, &old);
            rws
        };

        let mut rws = written();
        priced_fee_pass(&mut rws);
        assert_eq!(
            info(&rws, &created),
            StateValueInfo::Computed(PRICES.written_metadata(None, 8, key_size(&created), 9))
        );
        // The value did not grow, so the deposits stay.
        assert_eq!(
            info(&rws, &modified),
            StateValueInfo::Computed(stored_metadata.clone())
        );
        assert_eq!(
            info(&rws, &without_metadata),
            StateValueInfo::Computed(metadata(0, 0, 0))
        );
        assert_eq!(info(&rws, &deleted), StateValueInfo::Deleted);
        assert!(matches!(
            class(&rws, &deleted),
            Some(WriteClass::Deletion { metadata }) if metadata == stored_metadata
        ));
        // A copy equal to its read is not a write.
        assert_eq!(info(&rws, &unchanged), StateValueInfo::NotComputed);
        assert!(class(&rws, &unchanged).is_none());
        assert_eq!(rws.entries[&created].write_bcs_size, 8);
        assert_eq!(rws.writes_unordered().count(), 4);

        let mut rws = written();
        fee_pass(&mut rws, StorageFeeMode::Free);
        assert_eq!(
            info(&rws, &created),
            StateValueInfo::Computed(metadata(0, 0, 9))
        );
        assert_eq!(
            info(&rws, &modified),
            StateValueInfo::Computed(stored_metadata)
        );
        assert_eq!(
            info(&rws, &without_metadata),
            StateValueInfo::Computed(StateValueMetadata::none())
        );
        assert_eq!(info(&rws, &deleted), StateValueInfo::Deleted);
        assert_eq!(rws.writes_unordered().count(), 4);
    }

    #[test]
    fn rollback_restores_what_the_fee_pass_computed_before_the_checkpoint() {
        let (old, first, second) = (7u64, 8u64, 9u64);
        let [rewritten, kept, created, deleted] = [1, 2, 3, 4].map(item);
        let mut rws = read_only([
            (rewritten.clone(), stored(&old, StateValueMetadata::none())),
            (kept.clone(), dne()),
            (created.clone(), dne()),
            (deleted.clone(), stored(&old, metadata(100, 50, 5))),
        ]);

        write(&mut rws, &rewritten, &first);
        publish(&mut rws, &kept, &first);
        priced_fee_pass(&mut rws);
        let before = [&rewritten, &kept, &created, &deleted].map(|key| {
            let entry = &rws.entries[key];
            (entry.write_bcs_size, entry.state_value_info.clone())
        });
        assert_eq!(before[0].1, StateValueInfo::Computed(metadata(0, 0, 0)));
        assert_eq!(before[2], (0, StateValueInfo::NotComputed));

        rws.checkpoint();
        write(&mut rws, &rewritten, &second);
        publish(&mut rws, &created, &second);
        remove(&mut rws, &deleted);
        priced_fee_pass(&mut rws);
        assert!(matches!(info(&rws, &created), StateValueInfo::Computed(_)));
        assert_eq!(info(&rws, &deleted), StateValueInfo::Deleted);
        // An entry not written since the first pass gets the same result.
        assert_eq!(info(&rws, &kept), before[1].1);

        rws.rollback(1).unwrap();
        let after = [&rewritten, &kept, &created, &deleted].map(|key| {
            let entry = &rws.entries[key];
            (entry.write_bcs_size, entry.state_value_info.clone())
        });
        assert_eq!(after, before);
        assert!(matches!(
            rws.entries[&rewritten].write,
            StorageWrite::LocalHeap { ptr, .. } if ptr == u64_ptr(&first)
        ));
        assert_eq!(rws.writes_unordered().count(), 2);
        // The session can end on the restored results.
        finalize(&mut rws).unwrap();
    }

    #[test]
    fn rollback_restores_a_write_the_fee_pass_demoted() {
        let (old, new) = (7u64, 8u64);
        let key = item(1);
        let mut rws = read_only([(key.clone(), stored(&old, metadata(100, 50, 5)))]);
        write(&mut rws, &key, &new);
        priced_fee_pass(&mut rws);

        rws.checkpoint();
        // Sets the value back to what storage holds.
        write(&mut rws, &key, &old);
        priced_fee_pass(&mut rws);
        assert!(class(&rws, &key).is_none());
        assert_eq!(info(&rws, &key), StateValueInfo::NotComputed);

        rws.rollback(1).unwrap();
        assert!(matches!(
            class(&rws, &key),
            Some(WriteClass::Modification { ptr, bcs_size: 8, .. }) if ptr == u64_ptr(&new)
        ));
        assert_eq!(
            info(&rws, &key),
            StateValueInfo::Computed(metadata(100, 50, 5))
        );
    }

    #[test]
    fn rollback_restores_the_written_groups() {
        static GROUP_TY: Type = Type::U8;
        let group_key =
            |n| InMemoryStorageKey::resource_group(addr(n), GlobalArenaPtr::from_static(&GROUP_TY));
        let mut rws = ResourceReadWriteSet::new();
        rws.groups.insert(group_key(1), GroupEntry::default());
        rws.checkpoint();
        rws.groups.clear();
        rws.groups.insert(group_key(2), GroupEntry::default());

        rws.rollback(1).unwrap();
        assert_eq!(rws.groups.keys().collect::<Vec<_>>(), vec![&group_key(1)]);
    }

    #[test]
    fn clear_writes_keeps_only_the_reads() {
        static GROUP_TY: Type = Type::U8;
        let (old, new) = (7u64, 8u64);
        let [modified, created, read] = [1, 2, 3].map(item);
        let mut rws = read_only([
            (modified.clone(), stored(&old, metadata(100, 50, 5))),
            (created.clone(), StorageRead::DoesNotExist { version: None }),
            (read.clone(), stored(&old, StateValueMetadata::none())),
        ]);
        write(&mut rws, &modified, &new);
        priced_fee_pass(&mut rws);
        rws.checkpoint();
        write(&mut rws, &modified, &old);
        publish(&mut rws, &created, &new);
        rws.groups.insert(
            InMemoryStorageKey::resource_group(addr(1), GlobalArenaPtr::from_static(&GROUP_TY)),
            GroupEntry::default(),
        );
        let reads_before = rws.reads_unordered().count();

        rws.clear_writes();
        assert_eq!(rws.writes_unordered().count(), 0);
        assert_eq!(rws.reads_unordered().count(), reads_before);
        assert!(rws.groups.is_empty());
        assert_eq!(
            (
                rws.journal_len(),
                rws.checkpoint_depth(),
                rws.current_epoch()
            ),
            (0, 0, 0)
        );
        for entry in rws.entries.values() {
            assert!(matches!(entry.write, StorageWrite::NotModified));
            assert_eq!(entry.write_bcs_size, 0);
            assert!(matches!(
                entry.state_value_info,
                StateValueInfo::NotComputed
            ));
        }
    }

    #[test]
    fn writes_after_the_fee_pass_keep_its_metadata() {
        let (old, new, newer) = (7u64, 8u64, 9u64);
        let stored_metadata = metadata(100, 50, 5);
        let [priced, unpriced, reverted] = [1, 2, 3].map(item);
        let mut rws = read_only([
            (priced.clone(), stored(&old, StateValueMetadata::none())),
            (unpriced.clone(), stored(&old, StateValueMetadata::none())),
            (reverted.clone(), stored(&old, stored_metadata.clone())),
        ]);
        write(&mut rws, &priced, &new);
        write(&mut rws, &reverted, &new);
        priced_fee_pass(&mut rws);

        // In the same epoch, the copies are written in place.
        rws.entries.get_mut(&priced).unwrap().write = StorageWrite::LocalHeap {
            ptr: u64_ptr(&newer),
            epoch: 0,
        };
        rws.entries.get_mut(&reverted).unwrap().write = StorageWrite::LocalHeap {
            ptr: u64_ptr(&old),
            epoch: 0,
        };
        write(&mut rws, &unpriced, &new);
        finalize(&mut rws).unwrap();

        // Written by the pass and again after it: the pass's metadata.
        assert!(matches!(
            class(&rws, &priced),
            Some(WriteClass::Modification { ptr, bcs_size: 8, metadata: written })
                if ptr == u64_ptr(&newer) && written == metadata(0, 0, 0)
        ));
        // Written only after the pass: the metadata in storage, which the
        // pass would have upgraded.
        assert!(matches!(
            class(&rws, &unpriced),
            Some(WriteClass::Modification { bcs_size: 8, metadata: written, .. })
                if written == StateValueMetadata::none()
        ));
        // Set back to the value in storage: not a write.
        assert!(class(&rws, &reverted).is_none());
    }

    #[test]
    fn a_slot_created_after_the_fee_pass_fails_the_session() {
        let value = 7u64;
        let key = item(1);

        // A new slot.
        let mut rws = read_only([(key.clone(), dne())]);
        priced_fee_pass(&mut rws);
        publish(&mut rws, &key, &value);
        assert!(finalize(&mut rws).is_err());

        // A slot the pass saw deleted, put back with the value it had.
        let mut rws = read_only([(key.clone(), stored(&value, metadata(100, 50, 5)))]);
        remove(&mut rws, &key);
        priced_fee_pass(&mut rws);
        publish(&mut rws, &key, &value);
        assert!(finalize(&mut rws).is_err());

        // The same slot, still deleted.
        let mut rws = read_only([(key.clone(), stored(&value, metadata(100, 50, 5)))]);
        remove(&mut rws, &key);
        priced_fee_pass(&mut rws);
        finalize(&mut rws).unwrap();

        // A group the pass saw deleted, with no member written any more.
        static GROUP_TY: Type = Type::U8;
        let group_key =
            InMemoryStorageKey::resource_group(addr(1), GlobalArenaPtr::from_static(&GROUP_TY));
        let stored_group =
            GroupSlot::stored(GroupSize::from_members([(1, 8)]), metadata(100, 50, 5));
        let mut rws = ResourceReadWriteSet::new();
        rws.groups.insert(group_key, GroupEntry {
            members: vec![],
            slot_before: stored_group,
            slot: Some(GroupSlot::absent()),
        });
        assert!(finalize(&mut rws).is_err());
    }

    #[test]
    fn group_slot_follows_member_deletions_around_the_fee_pass() {
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = ctx.try_execution_context(0).unwrap();
        let [group_ty, a_ty, b_ty, c_ty] = ["Group", "A", "B", "C"].map(|name| {
            let tag = TypeTag::Struct(Box::new(StructTag {
                address: AccountAddress::ONE,
                module: Identifier::new("m").unwrap(),
                name: Identifier::new(name).unwrap(),
                type_args: vec![],
            }));
            intern_type_tag(&tag, &guard).unwrap()
        });
        let [a, b, c] = [a_ty, b_ty, c_ty].map(|ty| InMemoryStorageKey::Resource {
            address: addr(1),
            ty,
        });
        let tag_len = |key: &InMemoryStorageKey| {
            bcs::serialized_size(&nominal_tag(key.value_ty()).unwrap()).unwrap()
        };
        let group_key = InMemoryStorageKey::resource_group(addr(1), group_ty);
        let size_of = |members: &[(&InMemoryStorageKey, usize)]| {
            GroupSize::from_members(members.iter().map(|(key, size)| (tag_len(key), *size)))
        };
        let stored_group = GroupSlot::stored(
            size_of(&[(&a, 5), (&b, 4), (&c, 6)]),
            StateValueMetadata::none(),
        );
        let provider = Provider::with_group_slot(&group_key, stored_group.clone());

        // Members read from the group, none written.
        let members_read = || {
            let mut rws = ResourceReadWriteSet::new();
            for (key, size) in [(&a, 5), (&b, 4), (&c, 6)] {
                rws.entries.insert(key.clone(), Entry {
                    group: Some(group_ty),
                    ..entry(
                        sized_ext_read(fake_ptr(0x80), size),
                        StorageWrite::NotModified,
                    )
                });
            }
            rws
        };
        let delete = |rws: &mut ResourceReadWriteSet, key: &InMemoryStorageKey| {
            rws.entries.get_mut(key).unwrap().write = StorageWrite::Deleted { epoch: 0 };
        };
        let layouts = ValueLayoutTable::new();
        // SAFETY (for both helpers): no entry holds a local copy.
        let pass = |rws: &mut ResourceReadWriteSet, provider: &Provider| {
            unsafe { rws.record_fee_pass(&layouts, provider, StorageFeeMode::Priced(&PRICES), 9) }
                .unwrap();
        };
        let end = |rws: &mut ResourceReadWriteSet, provider: &Provider| unsafe {
            rws.finalize_writes(&layouts, provider)
        };

        // Written by the pass and again after it: the final size, with the
        // metadata the pass computed.
        let mut rws = members_read();
        delete(&mut rws, &a);
        pass(&mut rws, &provider);
        let upgraded = GroupSlot::stored(size_of(&[(&b, 4), (&c, 6)]), metadata(0, 0, 0));
        assert_eq!(rws.groups[&group_key].slot, Some(upgraded));
        delete(&mut rws, &b);
        end(&mut rws, &provider).unwrap();
        let group = &rws.groups[&group_key];
        assert_eq!(group.slot_before, stored_group);
        assert_eq!(
            group.slot,
            Some(GroupSlot::stored(size_of(&[(&c, 6)]), metadata(0, 0, 0)))
        );

        // Written only after the pass: the metadata in storage.
        let mut rws = members_read();
        pass(&mut rws, &provider);
        assert!(rws.groups.is_empty());
        delete(&mut rws, &a);
        end(&mut rws, &provider).unwrap();
        let group = &rws.groups[&group_key];
        assert_eq!(group.slot_before, stored_group);
        assert_eq!(
            group.slot,
            Some(GroupSlot::stored(
                size_of(&[(&b, 4), (&c, 6)]),
                StateValueMetadata::none()
            ))
        );

        // Emptied after the pass: deleted.
        let mut rws = members_read();
        delete(&mut rws, &a);
        pass(&mut rws, &provider);
        delete(&mut rws, &b);
        delete(&mut rws, &c);
        end(&mut rws, &provider).unwrap();
        assert_eq!(rws.groups[&group_key].slot, Some(GroupSlot::absent()));

        // The slot served does not hold the members read: no slot is computed.
        let mut rws = members_read();
        delete(&mut rws, &a);
        pass(&mut rws, &Provider::empty());
        assert_eq!(rws.groups[&group_key].slot, None);
        end(&mut rws, &Provider::empty()).unwrap();
        assert_eq!(rws.groups[&group_key].slot, None);
    }

    #[test]
    fn group_size_follows_member_writes() {
        let ctx = GlobalContext::with_num_execution_workers(1);
        let guard = ctx.try_execution_context(0).unwrap();
        let [created, modified, deleted, untouched] =
            ["Created", "Modified", "Deleted", "Untouched"].map(|name| {
                let tag = TypeTag::Struct(Box::new(StructTag {
                    address: AccountAddress::ONE,
                    module: Identifier::new("m").unwrap(),
                    name: Identifier::new(name).unwrap(),
                    type_args: vec![],
                }));
                InMemoryStorageKey::Resource {
                    address: addr(1),
                    ty: intern_type_tag(&tag, &guard).unwrap(),
                }
            });
        let tag_len = |key: &InMemoryStorageKey| {
            bcs::serialized_size(&nominal_tag(key.value_ty()).unwrap()).unwrap()
        };

        let ptr = fake_ptr(0x80);
        let local = StorageWrite::LocalHeap { ptr, epoch: 0 };
        let mut rws = ResourceReadWriteSet::new();
        rws.entries.insert(created.clone(), Entry {
            write_bcs_size: 3,
            ..entry(dne(), local)
        });
        rws.entries.insert(modified.clone(), Entry {
            write_bcs_size: 2,
            ..entry(sized_ext_read(ptr, 5), local)
        });
        rws.entries.insert(
            deleted.clone(),
            entry(sized_ext_read(ptr, 4), StorageWrite::Deleted { epoch: 0 }),
        );
        let written = [created.clone(), modified.clone(), deleted.clone()];

        let before = GroupSize::from_members([
            (tag_len(&modified), 5),
            (tag_len(&deleted), 4),
            (tag_len(&untouched), 6),
        ]);
        let after = GroupSize::from_members([
            (tag_len(&created), 3),
            (tag_len(&modified), 2),
            (tag_len(&untouched), 6),
        ]);
        assert_eq!(
            group_size_after_writes(&rws.entries, before, &written).unwrap(),
            Some(after)
        );

        // A group that does not hold the members read cannot lose them.
        assert_eq!(
            group_size_after_writes(&rws.entries, GroupSize::default(), &written).unwrap(),
            None
        );
    }

    #[test]
    fn pruning_fails_on_a_comparison_it_cannot_decide() {
        // Both sides hold the same value, so only the missing layout can fail.
        assert!(writes_after_pruning(&key_c(1), &7, &7).is_err());
    }

    // -- GC scan --------------------------------------------------------------

    #[test]
    fn scan_relocates_local_writes_but_not_external_reads() {
        // A from-space heap holding one object whose payload is a u64.
        let mut heap = Heap::new(4096);
        let payload: u64 = 0xABCD;
        // SAFETY: write a valid `[header | payload]` block at the bump pointer
        // and advance it, mirroring the allocator's layout.
        let local = unsafe {
            let header_start = heap.bump_ptr;
            let obj = header_start.add(OBJECT_HEADER_SIZE);
            let total = OBJECT_HEADER_SIZE + 8;
            write_object_header(obj, DescriptorId(1), total as u32);
            (obj as *mut u64).write(payload);
            heap.bump_ptr = header_start.add(total);
            NonNull::new_unchecked(obj)
        };

        // To-space for the copy; kept alive for the duration of the scan.
        let mut to_space = vec![0u64; 512].into_boxed_slice();
        let mut scanner = RootScanner::for_test(&heap, to_space.as_mut_ptr() as *mut u8);

        // One committed (external) resource and one locally-written resource.
        let k_ext = key_a(1);
        let k_local = key_a(2);
        let ext = fake_ptr(0xDEAD);
        let mut rws = ResourceReadWriteSet::new();
        rws.entries.insert(k_ext.clone(), Entry {
            read: ext_read(ext),
            write: StorageWrite::NotModified,
            write_bcs_size: 0,
            state_value_info: StateValueInfo::NotComputed,
            group: None,
        });
        rws.entries.insert(k_local.clone(), Entry {
            read: dne(),
            write: StorageWrite::LocalHeap {
                ptr: local,
                epoch: 0,
            },
            write_bcs_size: 0,
            state_value_info: StateValueInfo::NotComputed,
            group: None,
        });

        rws.scan(&mut scanner);

        // The external read is owned by the provider and must not be relocated.
        match rws.entries[&k_ext].read {
            StorageRead::ExternalHeap { ptr, .. } => assert_eq!(ptr, ext),
            StorageRead::DoesNotExist { .. } => panic!("external read must survive the scan"),
        }
        // The local write is relocated into to-space, payload preserved.
        match rws.entries[&k_local].write {
            StorageWrite::LocalHeap { ptr, .. } => {
                assert_ne!(ptr, local, "local write must be relocated");
                // SAFETY: `ptr` is the relocated object in to-space.
                assert_eq!(unsafe { (ptr.as_ptr() as *const u64).read() }, payload);
            },
            StorageWrite::NotModified | StorageWrite::Deleted { .. } => {
                panic!("local write must stay a LocalHeap write")
            },
        }
    }
}
