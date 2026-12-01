// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! This module defines the physical storage schema for hot state value, it is
//! similar to the cold state, but note that the version here means
//! `hot_since_version`, which indicates when the value becomes hot or gets
//! refreshed in the hot state.
//!
//! ```text
//! |<--------------- key ---------------->|<-------- value -------->|
//! |  state key hash | hot since version  |  Option<HotStateEntry>  |
//! ```
//!
//! `HotStateEntry` is either `Occupied` or `Vacant`. `None` means the key was
//! evicted from hot state at that version.

use crate::schema::{ensure_slice_len_eq, HOT_STATE_VALUE_BY_KEY_HASH_CF_NAME};
use anyhow::Result;
use aptos_crypto::HashValue;
use aptos_schemadb::{
    define_schema,
    schema::{KeyCodec, ValueCodec},
};
use aptos_types::{
    state_store::{state_slot::ColdCopy, state_value::StateValue},
    transaction::Version,
};
use byteorder::{BigEndian, ReadBytesExt, WriteBytesExt};
#[cfg(any(test, feature = "fuzzing"))]
use proptest_derive::Arbitrary;
use serde::{Deserialize, Serialize};
use std::{io::Write, mem::size_of};

/// `Version` is the version when this key is changed in hot state, could be
/// updated, refreshed, or evicted.
type Key = (HashValue, Version);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(any(test, feature = "fuzzing"), derive(Arbitrary))]
pub(crate) enum HotStateEntry {
    Occupied {
        value: StateValue,
        value_version: Version,
        cold_copy: ColdCopy,
    },
    Vacant {
        cold_copy: ColdCopy,
    },
}

define_schema!(
    HotStateValueByKeyHashSchema,
    Key,
    Option<HotStateEntry>,
    HOT_STATE_VALUE_BY_KEY_HASH_CF_NAME
);

impl KeyCodec<HotStateValueByKeyHashSchema> for Key {
    fn encode_key(&self) -> Result<Vec<u8>> {
        let mut encoded = vec![];
        encoded.write_all(self.0.as_ref())?;
        encoded.write_u64::<BigEndian>(!self.1)?;
        Ok(encoded)
    }

    fn decode_key(data: &[u8]) -> Result<Self> {
        const VERSION_SIZE: usize = size_of::<Version>();

        ensure_slice_len_eq(data, VERSION_SIZE + HashValue::LENGTH)?;
        let state_key_hash = HashValue::from_slice(&data[..HashValue::LENGTH])?;
        let version = !(&data[HashValue::LENGTH..]).read_u64::<BigEndian>()?;
        Ok((state_key_hash, version))
    }
}

impl ValueCodec<HotStateValueByKeyHashSchema> for Option<HotStateEntry> {
    fn encode_value(&self) -> Result<Vec<u8>> {
        bcs::to_bytes(self).map_err(Into::into)
    }

    fn decode_value(data: &[u8]) -> Result<Self> {
        bcs::from_bytes(data)
            .or_else(|e| {
                bcs::from_bytes::<Option<LegacyHotStateEntry>>(data)
                    .map(|entry| entry.map(Into::into))
                    .map_err(|_| e)
            })
            .map_err(Into::into)
    }
}

/// The layout from before `ColdCopy`. Every write went to cold too, so these are in sync.
///
/// TODO(HotState): remove after the next release. Nodes wipe the hot state KV on restart, so no
/// rows will be left in this layout.
#[derive(Deserialize)]
#[cfg_attr(test, derive(Arbitrary, Debug, Serialize))]
enum LegacyHotStateEntry {
    Occupied {
        value: StateValue,
        value_version: Version,
    },
    Vacant,
}

impl From<LegacyHotStateEntry> for HotStateEntry {
    fn from(entry: LegacyHotStateEntry) -> Self {
        match entry {
            LegacyHotStateEntry::Occupied {
                value,
                value_version,
            } => Self::Occupied {
                value,
                value_version,
                cold_copy: ColdCopy::InSync,
            },
            LegacyHotStateEntry::Vacant => Self::Vacant {
                cold_copy: ColdCopy::InSync,
            },
        }
    }
}

#[cfg(test)]
mod test;
