// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    types::{FastHashMap, TxnIndex, UnsyncGroupError},
    BlockStateStats,
};
use anyhow::anyhow;
use aptos_aggregator::types::DelayedFieldValue;
use aptos_types::{
    block_executor::value::SpeculativeValue,
    error::{code_invariant_error, PanicError},
    state_store::state_key::StateKey,
    vm::modules::AptosModuleExtension,
};
use aptos_vm_types::{resolver::ResourceGroupSize, resource_group_adapter::group_size_as_sum};
use bytes::Bytes;
use mono_move_runtime::SharedArena;
use move_binary_format::{file_format::CompiledScript, CompiledModule};
use move_core_types::language_storage::{ModuleId, StructTag};
use move_vm_runtime::{Module, Script};
use move_vm_types::code::{ModuleCache, ModuleCode, UnsyncModuleCache, UnsyncScriptCache};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fmt::Debug,
    hash::Hash,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

/// A resource group's current members. [`None`] if the group does not exist
/// in storage.
type ResourceGroupEntry = Option<BTreeMap<StructTag, Bytes>>;

/// UnsyncMap is designed to mimic the functionality of MVHashMap for sequential execution.
/// In this case only the latest recorded version is relevant, simplifying the implementation.
pub struct UnsyncMap<K, T, V, I> {
    resource_map: RefCell<FastHashMap<K, V>>,
    group_cache: RefCell<FastHashMap<K, RefCell<(FastHashMap<T, V>, ResourceGroupSize)>>>,
    delayed_field_map: RefCell<FastHashMap<I, DelayedFieldValue>>,

    // Code caches for modules and scripts.
    module_cache:
        UnsyncModuleCache<ModuleId, CompiledModule, Module, AptosModuleExtension, Option<TxnIndex>>,
    script_cache: UnsyncScriptCache<[u8; 32], CompiledScript, Script>,

    total_base_resource_size: AtomicU64,
    total_base_delayed_field_size: AtomicU64,

    /// The arena that holds flat values MonoMove uses, converted from storage
    /// BCS format. Transactions obtain pointers to this arena on reads. This
    /// arena is per-block and append only. It is never reset and is simply
    /// dropped together with the map.
    ///
    /// Set to [`None`] if MonoMove is not used.
    arena: Option<RefCell<Arc<SharedArena>>>,
    /// Current members of each resource group touched this block, initialized
    /// from storage on the first touch and then overwritten when transaction
    /// commits.
    // TODO(perf): consider using interned type and an unordered map here.
    // TODO(cleanup): unify with grpup cache used by V1 VM.
    groups: RefCell<FastHashMap<StateKey, ResourceGroupEntry>>,
}

impl<K, T, V, I> UnsyncMap<K, T, V, I>
where
    K: Hash + Clone + Eq + Debug,
    T: Hash + Clone + Debug + Eq + Serialize,
    V: SpeculativeValue,
    I: Hash + Clone + Copy + Eq,
{
    /// Size of arena used by MonoMove to deserialize BCS values from storage
    /// into MonoMove memory representation.
    // TODO(completeness, security): make this configurable, rewrite arena so it
    // can grow dynamically. The arena is shared by the whole block, transactions
    // can drive it to exhaustion through their reads, and a rollback does not
    // reclaim what the transaction allocated.
    const RESOURCE_ARENA_BYTES: usize = 64 * 1024 * 1024;

    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            resource_map: RefCell::new(FastHashMap::default()),
            module_cache: UnsyncModuleCache::empty(),
            script_cache: UnsyncScriptCache::empty(),
            group_cache: RefCell::new(FastHashMap::default()),
            delayed_field_map: RefCell::new(FastHashMap::default()),
            total_base_resource_size: AtomicU64::new(0),
            total_base_delayed_field_size: AtomicU64::new(0),
            arena: None,
            groups: RefCell::new(FastHashMap::default()),
        }
    }

    pub fn with_mono_move_arena(mut self, enabled: bool) -> Self {
        if enabled {
            #[allow(clippy::arc_with_non_send_sync)]
            let arena = Arc::new(SharedArena::new(Self::RESOURCE_ARENA_BYTES));
            self.arena = Some(RefCell::new(arena));
        }
        self
    }

    /// Returns the module cache for this [UnsyncMap].
    pub fn module_cache(
        &self,
    ) -> &UnsyncModuleCache<ModuleId, CompiledModule, Module, AptosModuleExtension, Option<TxnIndex>>
    {
        &self.module_cache
    }

    /// Returns the script cache for this [UnsyncMap].
    pub fn script_cache(&self) -> &UnsyncScriptCache<[u8; 32], CompiledScript, Script> {
        &self.script_cache
    }

    /// Returns all modules stored inside [UnsyncMap].
    pub fn into_modules_iter(
        self,
    ) -> impl Iterator<
        Item = (
            ModuleId,
            Arc<ModuleCode<CompiledModule, Module, AptosModuleExtension>>,
        ),
    > {
        self.module_cache.into_modules_iter()
    }

    pub fn stats(&self) -> BlockStateStats {
        BlockStateStats {
            num_resources: self.resource_map.borrow().len(),
            num_resource_groups: self.group_cache.borrow().len(),
            num_delayed_fields: self.delayed_field_map.borrow().len(),
            num_modules: self.module_cache.num_modules(),
            base_resources_size: self.total_base_resource_size.load(Ordering::Relaxed),
            base_delayed_fields_size: self.total_base_delayed_field_size.load(Ordering::Relaxed),
        }
    }

    pub fn set_group_base_values(
        &self,
        group_key: K,
        base_values: impl IntoIterator<Item = (T, V)>,
    ) -> anyhow::Result<()> {
        let base_map = base_values.into_iter().collect::<FastHashMap<_, _>>();
        let base_size = group_size_as_sum(
            base_map
                .iter()
                .flat_map(|(t, v)| v.bytes_len().map(|s| (t, s))),
        )
        .map_err(|e| {
            anyhow!(
                "Tag serialization error in resource group at {:?}: {:?}",
                group_key.clone(),
                e
            )
        })?;
        assert!(
            self.group_cache
                .borrow_mut()
                .insert(group_key, RefCell::new((base_map, base_size)))
                .is_none(),
            "UnsyncMap group cache must be empty to provide base values"
        );
        Ok(())
    }

    pub fn update_tagged_base_value_with_layout(&self, group_key: K, tag: T, value: V) {
        self.group_cache
            .borrow_mut()
            .get_mut(&group_key)
            .expect("Unable to fetch the entry for the group key in group_cache")
            .borrow_mut()
            .0
            .insert(tag, value);
    }

    pub fn get_group_size(&self, group_key: &K) -> Option<ResourceGroupSize> {
        self.group_cache
            .borrow()
            .get(group_key)
            .map(|entry| entry.borrow().1)
    }

    pub fn fetch_group_tagged_data(
        &self,
        group_key: &K,
        value_tag: &T,
    ) -> Result<V, UnsyncGroupError> {
        self.group_cache.borrow().get(group_key).map_or(
            Err(UnsyncGroupError::Uninitialized),
            |group_map| {
                group_map
                    .borrow()
                    .0
                    .get(value_tag)
                    .cloned()
                    .ok_or(UnsyncGroupError::TagNotFound)
            },
        )
    }

    /// Contains the latest group ops for the given group key.
    pub fn finalize_group(
        &self,
        group_key: &K,
    ) -> (
        impl Iterator<Item = (T, V)> + use<K, T, V, I>,
        ResourceGroupSize,
    ) {
        let binding = self.group_cache.borrow();
        let group = binding
            .get(group_key)
            .expect("Resource group must be cached")
            .borrow();

        (group.0.clone().into_iter(), group.1)
    }

    pub fn insert_group_ops(
        &self,
        group_key: &K,
        group_ops: impl IntoIterator<Item = (T, V)>,
        group_size: ResourceGroupSize,
    ) -> Result<(), PanicError> {
        for (tag, value) in group_ops.into_iter() {
            self.insert_group_op(group_key, tag, value)?;
        }
        self.group_cache
            .borrow_mut()
            .get_mut(group_key)
            .expect("Resource group must be cached")
            .borrow_mut()
            .1 = group_size;
        Ok(())
    }

    fn insert_group_op(&self, group_key: &K, value_tag: T, v: V) -> Result<(), PanicError> {
        use aptos_types::write_set::WriteOpKind::*;
        use std::collections::hash_map::Entry::*;
        match (
            self.group_cache
                .borrow_mut()
                .get_mut(group_key)
                .expect("Resource group must be cached")
                .borrow_mut()
                .0
                .entry(value_tag.clone()),
            v.write_op_kind(),
        ) {
            (Occupied(entry), Deletion) => {
                entry.remove();
            },
            (Occupied(mut entry), Modification) => {
                entry.insert(v);
            },
            (Vacant(entry), Creation) => {
                entry.insert(v);
            },
            (_, kind) => {
                return Err(code_invariant_error(format!(
                    "WriteOp kind {:?} not consistent with the existing value at tag {:?}",
                    kind, value_tag,
                )));
            },
        }

        Ok(())
    }

    pub fn fetch_data(&self, key: &K) -> Option<V> {
        self.resource_map.borrow().get(key).cloned()
    }

    pub fn fetch_group_data(&self, key: &K) -> Option<Vec<(T, V)>> {
        self.group_cache.borrow().get(key).map(|group_map| {
            group_map
                .borrow()
                .0
                .iter()
                .map(|(tag, value)| (tag.clone(), value.clone()))
                .collect()
        })
    }

    pub fn fetch_delayed_field(&self, id: &I) -> Option<DelayedFieldValue> {
        self.delayed_field_map.borrow().get(id).cloned()
    }

    pub fn write(&self, key: K, value: V) {
        self.resource_map.borrow_mut().insert(key, value);
    }

    pub fn set_base_value(&self, key: K, value: V) {
        let cur_size = value.bytes_len();
        if self.resource_map.borrow_mut().insert(key, value).is_none() {
            if let Some(cur_size) = cur_size {
                self.total_base_resource_size
                    .fetch_add(cur_size as u64, Ordering::Relaxed);
            }
        }
    }

    pub fn write_delayed_field(&self, id: I, value: DelayedFieldValue) {
        self.delayed_field_map.borrow_mut().insert(id, value);
    }

    pub fn set_base_delayed_field(&self, id: I, value: DelayedFieldValue) {
        self.total_base_delayed_field_size.fetch_add(
            value.get_approximate_memory_size() as u64,
            Ordering::Relaxed,
        );
        self.delayed_field_map.borrow_mut().insert(id, value);
    }

    /// Returns the reference to the MonoMove arena.
    pub fn resource_arena(&self) -> Option<Arc<SharedArena>> {
        self.arena.as_ref().map(|arena| arena.borrow().clone())
    }

    /// Returns the group if exists in the cache.
    pub fn get_group(&self, key: &StateKey) -> Option<ResourceGroupEntry> {
        self.groups.borrow().get(key).cloned()
    }

    /// Returns the group member's bytes if the group is cached. The outer
    /// option tells whether the group is cached, the inner one whether it has
    /// this member.
    pub fn get_group_member(&self, key: &StateKey, tag: &StructTag) -> Option<Option<Bytes>> {
        self.groups
            .borrow()
            .get(key)
            .map(|entry| entry.as_ref().and_then(|members| members.get(tag).cloned()))
    }

    /// Initializes or overwrites the group.
    pub fn insert_group(&self, key: StateKey, members: ResourceGroupEntry) {
        self.groups.borrow_mut().insert(key, members);
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::types::test::{KeyType, TestValue};
    use claims::{assert_err, assert_err_eq, assert_none, assert_ok, assert_ok_eq, assert_some_eq};
    use std::collections::HashMap;

    fn finalize_group_as_hashmap(
        map: &UnsyncMap<KeyType<Vec<u8>>, usize, TestValue, ()>,
        key: &KeyType<Vec<u8>>,
    ) -> HashMap<usize, TestValue> {
        map.finalize_group(key).0.collect()
    }

    // TODO[agg_v2](test) Add tests with non trivial layout
    #[test]
    fn group_commit_idx() {
        let ap = KeyType(b"/foo/f".to_vec());
        let map = UnsyncMap::<KeyType<Vec<u8>>, usize, TestValue, ()>::new();

        map.set_group_base_values(
            ap.clone(),
            // base tag 1, 2, 3
            (1..4).map(|i| (i, TestValue::with_kind(i, true))),
        )
        .unwrap();
        assert_ok!(map.insert_group_op(&ap, 2, TestValue::with_kind(202, false)));
        assert_ok!(map.insert_group_op(&ap, 3, TestValue::with_kind(203, false)));
        let committed = finalize_group_as_hashmap(&map, &ap);

        // The value at tag 1 is from base, while 2 and 3 are from txn 3.
        assert_eq!(committed.len(), 3);
        assert_some_eq!(committed.get(&1), &TestValue::with_kind(1, true));
        assert_some_eq!(committed.get(&2), &TestValue::with_kind(202, false));
        assert_some_eq!(committed.get(&3), &TestValue::with_kind(203, false));

        assert_ok!(map.insert_group_op(&ap, 3, TestValue::with_kind(303, false)));
        assert_ok!(map.insert_group_op(&ap, 4, TestValue::with_kind(304, true)));
        let committed = finalize_group_as_hashmap(&map, &ap);
        assert_eq!(committed.len(), 4);
        assert_some_eq!(committed.get(&1), &TestValue::with_kind(1, true));
        assert_some_eq!(committed.get(&2), &TestValue::with_kind(202, false));
        assert_some_eq!(committed.get(&3), &TestValue::with_kind(303, false));
        assert_some_eq!(committed.get(&4), &TestValue::with_kind(304, true));

        assert_ok!(map.insert_group_op(&ap, 0, TestValue::with_kind(100, true)));
        assert_ok!(map.insert_group_op(&ap, 1, TestValue::deletion()));
        assert_err!(map.insert_group_op(&ap, 1, TestValue::deletion()));
        let committed = finalize_group_as_hashmap(&map, &ap);
        assert_eq!(committed.len(), 4);
        assert_some_eq!(committed.get(&0), &TestValue::with_kind(100, true));
        assert_none!(committed.get(&1));
        assert_some_eq!(committed.get(&2), &TestValue::with_kind(202, false));
        assert_some_eq!(committed.get(&3), &TestValue::with_kind(303, false));
        assert_some_eq!(committed.get(&4), &TestValue::with_kind(304, true));

        assert_ok!(map.insert_group_op(&ap, 0, TestValue::deletion()));
        assert_ok!(map.insert_group_op(&ap, 1, TestValue::with_kind(400, true)));
        assert_ok!(map.insert_group_op(&ap, 2, TestValue::deletion()));
        assert_ok!(map.insert_group_op(&ap, 3, TestValue::deletion()));
        assert_ok!(map.insert_group_op(&ap, 4, TestValue::deletion()));
        let committed = finalize_group_as_hashmap(&map, &ap);
        assert_eq!(committed.len(), 1);
        assert_some_eq!(committed.get(&1), &TestValue::with_kind(400, true));
    }

    #[should_panic]
    #[test]
    fn set_base_twice() {
        let ap = KeyType(b"/foo/f".to_vec());
        let map = UnsyncMap::<KeyType<Vec<u8>>, usize, TestValue, ()>::new();

        assert_ok!(map.set_group_base_values(
            ap.clone(),
            (1..4).map(|i| (i, TestValue::with_kind(i, true))),
        ));
        assert_ok!(map.set_group_base_values(
            ap.clone(),
            (1..4).map(|i| (i, TestValue::with_kind(i, true))),
        ));
    }

    #[should_panic]
    #[test]
    fn group_op_without_base() {
        let ap = KeyType(b"/foo/f".to_vec());
        let map = UnsyncMap::<KeyType<Vec<u8>>, usize, TestValue, ()>::new();

        assert_ok!(map.insert_group_op(&ap, 3, TestValue::with_kind(10, true)));
    }

    #[should_panic]
    #[test]
    fn group_no_path_exists() {
        let ap = KeyType(b"/foo/b".to_vec());
        let map = UnsyncMap::<KeyType<Vec<u8>>, usize, TestValue, ()>::new();

        let _ = map.finalize_group(&ap).0.collect::<Vec<_>>();
    }

    #[test]
    fn group_size() {
        let ap = KeyType(b"/foo/f".to_vec());
        let map = UnsyncMap::<KeyType<Vec<u8>>, usize, TestValue, ()>::new();

        assert_none!(map.get_group_size(&ap));

        map.set_group_base_values(
            ap.clone(),
            // base tag 1, 2, 3, 4
            (1..5).map(|i| (i, TestValue::creation_with_len(1))),
        )
        .unwrap();

        let tag: usize = 5;
        let one_entry_len = TestValue::creation_with_len(1).bytes_len().unwrap_or(0);
        let two_entry_len = TestValue::creation_with_len(2).bytes_len().unwrap_or(0);
        let three_entry_len = TestValue::creation_with_len(3).bytes_len().unwrap_or(0);
        let four_entry_len = TestValue::creation_with_len(4).bytes_len().unwrap_or(0);

        let base_size = group_size_as_sum(vec![(&tag, one_entry_len); 4].into_iter()).unwrap();
        assert_some_eq!(map.get_group_size(&ap), base_size);

        let exp_size = group_size_as_sum(vec![(&tag, two_entry_len); 2].into_iter().chain(vec![
            (
                &tag,
                one_entry_len
            );
            3
        ]))
        .unwrap();
        assert_err!(map.insert_group_ops(
            &ap,
            vec![(0, TestValue::modification_with_len(2))],
            exp_size,
        ));
        assert_err!(map.insert_group_ops(
            &ap,
            vec![(1, TestValue::creation_with_len(2))],
            exp_size,
        ));
        assert_ok!(map.insert_group_ops(
            &ap,
            vec![
                (0, TestValue::creation_with_len(2)),
                (1, TestValue::modification_with_len(2))
            ],
            exp_size
        ));
        assert_some_eq!(map.get_group_size(&ap), exp_size);

        let exp_size = group_size_as_sum(
            vec![(&tag, one_entry_len); 2]
                .into_iter()
                .chain(vec![(&tag, two_entry_len); 2])
                .chain(vec![(&tag, three_entry_len); 2]),
        )
        .unwrap();
        assert_ok!(map.insert_group_ops(
            &ap,
            vec![
                (4, TestValue::modification_with_len(3)),
                (5, TestValue::creation_with_len(3)),
            ],
            exp_size
        ));
        assert_some_eq!(map.get_group_size(&ap), exp_size);

        let exp_size = group_size_as_sum(
            vec![(&tag, one_entry_len); 2]
                .into_iter()
                .chain(vec![(&tag, three_entry_len); 2])
                .chain(vec![(&tag, four_entry_len); 2]),
        )
        .unwrap();
        assert_ok!(map.insert_group_ops(
            &ap,
            vec![
                (0, TestValue::modification_with_len(4)),
                (1, TestValue::modification_with_len(4))
            ],
            exp_size
        ));
        assert_some_eq!(map.get_group_size(&ap), exp_size);
    }

    #[test]
    fn group_value() {
        let ap = KeyType(b"/foo/f".to_vec());
        let map = UnsyncMap::<KeyType<Vec<u8>>, usize, TestValue, ()>::new();

        // Uninitialized before group is set, TagNotFound afterwards
        assert_err_eq!(
            map.fetch_group_tagged_data(&ap, &1),
            UnsyncGroupError::Uninitialized
        );

        map.set_group_base_values(
            ap.clone(),
            // base tag 1, 2, 3, 4
            (1..5).map(|i| (i, TestValue::creation_with_len(i))),
        )
        .unwrap();

        for i in 1..5 {
            assert_ok_eq!(
                map.fetch_group_tagged_data(&ap, &i),
                TestValue::creation_with_len(i)
            );
        }
        assert_err_eq!(
            map.fetch_group_tagged_data(&ap, &0),
            UnsyncGroupError::TagNotFound
        );
        assert_err_eq!(
            map.fetch_group_tagged_data(&ap, &6),
            UnsyncGroupError::TagNotFound
        );

        assert_ok!(map.insert_group_op(&ap, 1, TestValue::deletion()));
        assert_ok!(map.insert_group_op(&ap, 3, TestValue::modification_with_len(8)));
        assert_ok!(map.insert_group_op(&ap, 6, TestValue::creation_with_len(9)));

        assert_err_eq!(
            map.fetch_group_tagged_data(&ap, &1),
            UnsyncGroupError::TagNotFound,
        );
        assert_ok_eq!(
            map.fetch_group_tagged_data(&ap, &3),
            TestValue::modification_with_len(8)
        );
        assert_ok_eq!(
            map.fetch_group_tagged_data(&ap, &6),
            TestValue::creation_with_len(9)
        );

        // others unaffected.
        assert_err_eq!(
            map.fetch_group_tagged_data(&ap, &0),
            UnsyncGroupError::TagNotFound,
        );
        assert_ok_eq!(
            map.fetch_group_tagged_data(&ap, &2),
            TestValue::creation_with_len(2)
        );
        assert_ok_eq!(
            map.fetch_group_tagged_data(&ap, &4),
            TestValue::creation_with_len(4)
        );
    }
}
