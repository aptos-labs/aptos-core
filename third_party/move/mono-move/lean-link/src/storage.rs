// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Global storage of one request.
//!
//! A request starts from empty storage. Each call reads the storage its
//! predecessors committed, through the production `StateViewResourceProvider`,
//! and reports the final state it leaves: that storage plus its own writes. A
//! write set would not be comparable with another engine's, because the runtime
//! drops a write that equals the value it read.
//!
//! Resource groups and tables are refused by name: a group is one slot holding
//! several resources, and neither has a place in the payload's state.

use crate::{
    marshal::decode_bcs,
    payload::{Resource, Value},
};
use aptos_types::state_store::{
    state_key::StateKey, state_storage_usage::StateStorageUsage, state_value::StateValue,
    StateViewResult, TStateView,
};
use mono_move_core::{
    storage::resource_provider::{nominal_tag, InMemoryStorageKey},
    LayoutProvider,
};
use mono_move_runtime::{serialize, SessionEffects, WriteClass};
use move_core_types::account_address::AccountAddress;
use std::{collections::BTreeMap, ptr::NonNull};

/// One published resource: what the runtime reads back, and what the response
/// reports. The value is decoded when it is written, while its layout is known
/// to be published.
#[derive(Clone)]
struct Slot {
    bytes: StateValue,
    value: Value,
}

/// The resources published so far.
#[derive(Clone, Default)]
pub struct Storage {
    /// By address and canonical type name, the order the response lists them in.
    slots: BTreeMap<(AccountAddress, String), Slot>,
    /// The storage key of each slot, which is what a read names.
    keys: BTreeMap<StateKey, (AccountAddress, String)>,
}

impl Storage {
    /// This storage after a finished call's writes.
    pub fn after(
        &self,
        effects: &SessionEffects,
        layouts: &impl LayoutProvider,
    ) -> Result<Self, String> {
        let mut storage = self.clone();
        for (key, class, group) in effects.read_write_set().writes_unordered() {
            let InMemoryStorageKey::Resource { address, ty } = key else {
                return Err("a table item write is not supported by the adapter".to_string());
            };
            let tag = nominal_tag(*ty).map_err(|error| format!("{error:#}"))?;
            let name = tag.to_canonical_string();
            if group.is_some() {
                return Err(format!(
                    "a write of the resource group member {name} is not supported by the adapter"
                ));
            }
            let state_key = key.as_state_key().map_err(|error| format!("{error:#}"))?;
            let slot = (*address, name);
            match class {
                WriteClass::Creation(ptr) | WriteClass::Modification(ptr) => {
                    let ptr: NonNull<u8> = ptr;
                    // SAFETY: a written pointer refers to an initialized value
                    // of its key's type in the effects' frozen heap, which
                    // `effects` keeps alive and nothing collects.
                    let bytes = unsafe { serialize(layouts, ptr.as_ptr(), *ty) }
                        .map_err(|error| format!("failed to serialize {}: {error}", slot.1))?;
                    let value = decode_bcs(layouts, &bytes, *ty)?;
                    storage.keys.insert(state_key, slot.clone());
                    storage.slots.insert(slot, Slot {
                        bytes: StateValue::new_legacy(bytes.into()),
                        value,
                    });
                },
                WriteClass::Deletion => {
                    storage.keys.remove(&state_key);
                    storage.slots.remove(&slot);
                },
            }
        }
        Ok(storage)
    }

    /// The published resources, by address and type name.
    pub fn resources(&self) -> Vec<Resource> {
        self.slots
            .iter()
            .map(|((address, name), slot)| Resource {
                address: address.to_hex_literal(),
                resource: name.clone(),
                value: slot.value.clone(),
            })
            .collect()
    }
}

impl TStateView for Storage {
    type Key = StateKey;

    fn get_usage(&self) -> StateViewResult<StateStorageUsage> {
        Ok(StateStorageUsage::Untracked)
    }

    fn next_version(&self) -> u64 {
        0
    }

    fn get_state_value(&self, state_key: &StateKey) -> StateViewResult<Option<StateValue>> {
        Ok(self
            .keys
            .get(state_key)
            .and_then(|slot| self.slots.get(slot))
            .map(|slot| slot.bytes.clone()))
    }
}
