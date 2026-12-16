// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! A resource group's members and the write for the group's slot.

use aptos_types::write_set::WriteOp;
use bytes::Bytes;
use mono_move_core::GroupSize;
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

    pub fn size(&self) -> GroupSize {
        GroupSize::from_members(self.0.iter().map(|(tag, bytes)| (tag.len(), bytes.len())))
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
        let mut out = Vec::with_capacity(self.size().bcs_size());
        write_uleb128(&mut out, self.0.len());
        for (tag, bytes) in &self.0 {
            out.extend_from_slice(tag);
            write_uleb128(&mut out, bytes.len());
            out.extend_from_slice(bytes);
        }
        Bytes::from(out)
    }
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

    fn tag(idx: u32) -> Bytes {
        Bytes::from(idx.to_le_bytes().to_vec())
    }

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
        assert_eq!(view.size().bcs_size(), view.encode().len());
    }

    #[test]
    fn size_follows_member_changes() {
        let view = GroupView::new([
            (tag(1), Bytes::from(vec![7; 200])),
            (tag(2), Bytes::from(vec![1, 2])),
        ]);
        // Member 1 is modified, member 2 is deleted and member 3 is created.
        let changed = view.with_changes([
            (tag(1), Some(Bytes::from(vec![7; 3]))),
            (tag(2), None),
            (tag(3), Some(Bytes::new())),
        ]);

        let tag_len = tag(1).len();
        let mut size = view.size();
        size.remove_member(tag_len, 200).unwrap();
        size.add_member(tag_len, 3).unwrap();
        size.remove_member(tag_len, 2).unwrap();
        size.add_member(tag_len, 0).unwrap();
        assert_eq!(size, changed.size());
        assert_eq!(size.bcs_size(), changed.encode().len());

        // A group cannot lose a member it does not hold, and an empty group is
        // not stored.
        let mut empty = GroupSize::default();
        assert!(empty.remove_member(tag_len, 0).is_none());
        assert_eq!(empty.bcs_size(), 0);
    }
}
