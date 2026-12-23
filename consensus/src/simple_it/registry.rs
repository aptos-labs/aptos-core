// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::{Author, HashValue};
use anyhow::{ensure, Context, Result};
use aptos_types::{ml_dsa::MlDsa65PublicKey, on_chain_config::OnChainConfig};
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Deserialize)]
struct Manifest {
    epoch: u64,
    digest: Vec<u8>,
}

#[derive(Deserialize)]
pub(crate) struct Registry {
    previous: Manifest,
    next: Manifest,
}

impl OnChainConfig for Registry {
    const MODULE_IDENTIFIER: &'static str = "simple_it_registry";
    const TYPE_IDENTIFIER: &'static str = "Registry";
}

impl Registry {
    pub(crate) fn commitment(&self, epoch: u64) -> Result<HashValue> {
        ensure!(
            epoch > 0 && self.previous.epoch < self.next.epoch,
            "invalid manifest order"
        );
        let manifest = [&self.previous, &self.next]
            .into_iter()
            .find(|m| m.epoch == epoch)
            .context("no key manifest for requested epoch")?;
        HashValue::from_slice(&manifest.digest).context("invalid manifest digest length")
    }
}

pub(super) fn commitment(
    epoch: u64,
    interval: u64,
    checkpoint: &BTreeMap<Author, Vec<u8>>,
    messages: &BTreeMap<Author, MlDsa65PublicKey>,
) -> Result<HashValue> {
    Ok(HashValue::sha3_256_of(&bcs::to_bytes(&(
        b"APTOS::SimpleItRegistry::v1",
        epoch,
        interval,
        checkpoint,
        messages,
    ))?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn commitment_matches_concatenated_public_registry_files() {
        let checkpoint = BTreeMap::from([(Author::ONE, vec![3; 48])]);
        let key = aptos_types::ml_dsa::MlDsa65PrivateKey::from_seed(&[1; 32]);
        let messages = BTreeMap::from([(Author::ONE, key.public_key().clone())]);
        let mut bytes = b"APTOS::SimpleItRegistry::v1".to_vec();
        bytes.extend(7u64.to_le_bytes());
        bytes.extend(32u64.to_le_bytes());
        bytes.extend(bcs::to_bytes(&checkpoint).unwrap());
        bytes.extend(bcs::to_bytes(&messages).unwrap());
        let digest = commitment(7, 32, &checkpoint, &messages).unwrap();
        assert_eq!(digest, HashValue::sha3_256_of(&bytes));
        assert_ne!(digest, commitment(7, 33, &checkpoint, &messages).unwrap());
        assert_ne!(digest, commitment(8, 32, &checkpoint, &messages).unwrap());
    }

    #[test]
    fn manifest_never_substitutes_the_next_epoch() {
        let a = HashValue::random();
        let b = HashValue::random();
        let bytes = bcs::to_bytes(&((8u64, a.to_vec()), (9u64, b.to_vec()))).unwrap();
        let mut registry = Registry::deserialize_into_config(&bytes).unwrap();
        assert_eq!(registry.commitment(8).unwrap(), a);
        assert_eq!(registry.commitment(9).unwrap(), b);
        assert!(registry.commitment(10).is_err());
        registry.next.digest.pop();
        assert!(registry.commitment(9).is_err());
        registry.next.epoch = 8;
        assert!(registry.commitment(8).is_err());
    }
}
