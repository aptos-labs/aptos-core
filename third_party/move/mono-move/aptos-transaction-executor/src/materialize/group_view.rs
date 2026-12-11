// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A resource group's members and the write for the group's slot.

use aptos_types::write_set::WriteOp;
use bytes::Bytes;
use std::collections::BTreeMap;

/// A group's members, keyed by the BCS encoding of their tags. Byte order on
/// the keys is the order BCS writes map entries in, so encoding is a
/// concatenation.
#[derive(Clone, Default)]
pub struct GroupView(BTreeMap<Bytes, Bytes>);

impl GroupView {
    /// The view of `members`, each a tag's BCS encoding and the member's bytes.
    pub fn new(members: impl IntoIterator<Item = (Bytes, Bytes)>) -> Self {
        Self(members.into_iter().collect())
    }

    /// The bytes of the member whose tag encodes to `tag`.
    pub fn get(&self, tag: &[u8]) -> Option<&Bytes> {
        self.0.get(tag)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each member's tag encoding and bytes, in key order.
    pub fn iter(&self) -> impl Iterator<Item = (&Bytes, &Bytes)> {
        self.0.iter()
    }

    /// This view with `changes` applied, each a member's tag encoding and its
    /// new bytes, or [`None`] if it was deleted.
    pub fn with_changes(&self, changes: impl IntoIterator<Item = (Bytes, Option<Bytes>)>) -> Self {
        let mut members = self.0.clone();
        for (tag, bytes) in changes {
            match bytes {
                Some(bytes) => members.insert(tag, bytes),
                None => members.remove(&tag),
            };
        }
        Self(members)
    }

    /// The write for the group's slot: creation, modification or deletion by
    /// whether the group existed before and has members now.
    //
    // TODO(correctness): ops carry no `StateValueMetadata` (slot deposits,
    // refunds, creation time); the legacy VM's `WriteOpConverter` fills these.
    pub fn write_op(&self, existed: bool) -> Result<WriteOp, String> {
        Ok(match (existed, self.is_empty()) {
            (false, false) => WriteOp::legacy_creation(self.encode()),
            (true, false) => WriteOp::legacy_modification(self.encode()),
            (true, true) => WriteOp::legacy_deletion(),
            // Unreachable: a member deletion implies the member, and so the
            // group, existed in storage.
            (false, true) => return Err("an empty group emitted a write".to_string()),
        })
    }

    /// BCS-encodes the group: the member count, then each entry's tag and
    /// length-prefixed bytes in key order.
    pub fn encode(&self) -> Bytes {
        let len = uleb128_len(self.0.len())
            + self
                .0
                .iter()
                .map(|(tag, bytes)| tag.len() + uleb128_len(bytes.len()) + bytes.len())
                .sum::<usize>();
        let mut out = Vec::with_capacity(len);
        write_uleb128(&mut out, self.0.len());
        for (tag, bytes) in &self.0 {
            out.extend_from_slice(tag);
            write_uleb128(&mut out, bytes.len());
            out.extend_from_slice(bytes);
        }
        Bytes::from(out)
    }
}

fn uleb128_len(mut value: usize) -> usize {
    let mut len = 1;
    while value >= 0x80 {
        value >>= 7;
        len += 1;
    }
    len
}

fn write_uleb128(out: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7F) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_matches_bcs() {
        // Keys whose byte order differs from their numeric order, and a value
        // long enough to need a two-byte length.
        let members = BTreeMap::from([
            (1u32, Bytes::from(vec![7; 200])),
            (256, Bytes::from(vec![1, 2])),
            (2, Bytes::new()),
        ]);
        let view = GroupView::new(
            members
                .iter()
                .map(|(tag, bytes)| (Bytes::from(bcs::to_bytes(tag).unwrap()), bytes.clone())),
        );
        assert_eq!(view.encode(), bcs::to_bytes(&members).unwrap());
    }
}
