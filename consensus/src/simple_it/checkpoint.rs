// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Forge measurement only. Epoch SLH keys are fresh and bound to each validator
//! by the existing BLS registry. Only locally executed checkpoints are certified.
use super::{Author, Body, EpochState, HashValue, Message, NetworkSender};
use crate::counters::{PQ_CHECKPOINT_EVENTS, PQ_CHECKPOINT_SIGN_SECONDS};
use anyhow::{ensure, Result};
use aptos_crypto::{bls12381, hash::CryptoHash, Signature as _, SigningKey as _};
use aptos_crypto_derive::{BCSCryptoHash, CryptoHasher};
use aptos_types::ledger_info::LedgerInfo;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use slh_dsa::{
    signature::{Keypair, Signer, Verifier},
    Sha2_192s, Signature, SigningKey, VerifyingKey,
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::Arc,
};
use tokio::sync::mpsc;

#[derive(Clone, Debug, Serialize, Deserialize, CryptoHasher, BCSCryptoHash)]
struct SimpleItIdentity {
    author: Author,
    epoch: u64,
    genesis: HashValue,
    public: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize, CryptoHasher, BCSCryptoHash)]
struct SimpleItCheckpoint {
    genesis: HashValue,
    ledger: LedgerInfo,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Share {
    identity: SimpleItIdentity,
    binding: bls12381::Signature,
    digest: HashValue,
    signature: Vec<u8>,
}

pub(super) fn count(event: &str) {
    PQ_CHECKPOINT_EVENTS.with_label_values(&[event]).inc();
}

struct Entropy;
impl slh_dsa::signature::rand_core::TryRng for Entropy {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok(rand::rngs::OsRng.next_u32())
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        Ok(rand::rngs::OsRng.next_u64())
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        rand::rngs::OsRng.fill_bytes(dest);
        Ok(())
    }
}
impl slh_dsa::signature::rand_core::TryCryptoRng for Entropy {}

impl Share {
    fn verify(&self, peer: Author, epoch: &EpochState, genesis: HashValue) -> Result<()> {
        ensure!(
            self.identity.epoch == epoch.epoch
                && self.identity.author == peer
                && self.identity.genesis == genesis,
            "wrong checkpoint domain"
        );
        let validator = epoch
            .verifier
            .get_public_key(&peer)
            .ok_or_else(|| anyhow::anyhow!("unknown signer"))?;
        self.binding.verify(&self.identity, &validator)?;
        let vk = VerifyingKey::<Sha2_192s>::try_from(self.identity.public.as_slice())
            .map_err(|_| anyhow::anyhow!("invalid SLH key"))?;
        let sig = Signature::<Sha2_192s>::try_from(self.signature.as_slice())
            .map_err(|_| anyhow::anyhow!("invalid SLH signature"))?;
        vk.verify(self.digest.as_ref(), &sig)
            .map_err(|_| anyhow::anyhow!("incorrect SLH signature"))
    }
}

pub(super) enum Event {
    Commit(LedgerInfo),
    Receive(Author, u64, Share),
}

fn collectors(peers: &[Author], round: u64) -> Vec<Author> {
    let n = peers.len();
    let start = round as usize % n;
    (0..=n / 3)
        .map(|i| peers[super::rules::collector(start, i, n)])
        .collect()
}

pub(super) async fn run(
    epoch: Arc<EpochState>,
    genesis: HashValue,
    key: Arc<bls12381::PrivateKey>,
    net: Arc<NetworkSender>,
    mut rx: mpsc::Receiver<Event>,
    interval: u64,
) {
    let author = net.author();
    let peers = epoch.verifier.get_ordered_account_addresses();
    let quorum = 2 * peers.len() / 3 + 1;
    let epoch_number = epoch.epoch;
    // SLH-DSA is stateless. Share one immutable epoch key across three
    // blocking jobs. Queue digests only and retain a whole catch-up window.
    let retained = (super::HISTORY as u64).div_ceil(interval).max(64) as usize;
    let Ok(Some((key, identity, binding))) = tokio::task::spawn_blocking(move || {
        let secret = SigningKey::<Sha2_192s>::new(&mut Entropy);
        let identity = SimpleItIdentity {
            author,
            epoch: epoch_number,
            genesis,
            public: secret.verifying_key().to_bytes().to_vec(),
        };
        let binding = key.sign(&identity).ok()?;
        Some((Arc::new(secret), identity, binding))
    })
    .await
    else {
        count("binding_failed");
        return;
    };
    let mut jobs = VecDeque::<(u64, HashValue)>::new();
    let mut signing = tokio::task::JoinSet::new();
    let mut local = BTreeMap::new();
    let mut votes: BTreeMap<u64, HashMap<Author, Share>> = BTreeMap::new();
    let mut certified = std::collections::BTreeSet::new();
    loop {
        while signing.len() < 3 {
            let Some((round, digest)) = jobs.pop_front() else {
                break;
            };
            let secret = key.clone();
            signing.spawn_blocking(move || {
                let timer = PQ_CHECKPOINT_SIGN_SECONDS.start_timer();
                let signature: Signature<Sha2_192s> = secret.sign(digest.as_ref());
                timer.observe_duration();
                (round, digest, signature.to_bytes().to_vec())
            });
        }
        // When full, drain completions before accepting more work. Never
        // discard a scheduled signature or wait on our own completion path.
        let r = tokio::select! {
            result = signing.join_next(), if !signing.is_empty() => {
                let Some(Ok((round,digest,signature))) = result else {
                    count("sign_failed");
                    return;
                };
                count("signed");
                let share = Share { identity: identity.clone(), binding: binding.clone(), digest, signature };
                let recipients = collectors(&peers,round);
                net.send(Message::wire(epoch_number,round,Body::Checkpoint(Box::new(share.clone()))),
                         recipients.iter().copied().filter(|p| *p!=author).collect()).await;
                if recipients.contains(&author) { votes.entry(round).or_default().insert(author,share); }
                round
            },
            event = rx.recv(), if jobs.len() < retained => match event {
                None => break,
                Some(Event::Commit(ledger)) => {
                    let r = ledger.round();
                    let digest = SimpleItCheckpoint{genesis,ledger}.hash();
                    if let std::collections::btree_map::Entry::Vacant(entry) = local.entry(r) {
                        entry.insert(digest);
                        count("committed");
                        jobs.push_back((r,digest));
                        if jobs.len() == retained { count("sign_queue_full"); }
                    }
                    r
                },
                Some(Event::Receive(peer,r,share)) => {
                    if !collectors(&peers,r).contains(&author) || votes.get(&r).is_some_and(|v|v.contains_key(&peer)){continue;}
                    let verifier = epoch.clone();
                    let Ok(Some(share)) = tokio::task::spawn_blocking(move || share.verify(peer,&verifier,genesis).ok().map(|_|share)).await else {
                        count("vote_invalid"); continue;
                    };
                    votes.entry(r).or_default().insert(peer,share);
                    r
                },
            }
        };
        if let (Some(d), Some(shares)) = (local.get(&r), votes.get(&r)) {
            if shares.values().filter(|s| s.digest == *d).count() >= quorum && certified.insert(r) {
                count("certified");
            }
        }
        while votes.len() > retained {
            votes.pop_first();
        }
        while local.len() > retained {
            local.pop_first();
        }
        while certified.len() > retained {
            certified.pop_first();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aptos_types::validator_verifier::random_validator_verifier;

    #[test]
    fn checkpoint_requires_correct_key_peer_ledger_and_epoch() {
        let (keys, verifier) = random_validator_verifier(4, None, true);
        let epoch = EpochState::new(3, verifier);
        let author = keys[0].author();
        let secret = SigningKey::<Sha2_192s>::new(&mut Entropy);
        let genesis = HashValue::zero();
        let identity = SimpleItIdentity {
            author,
            epoch: 3,
            genesis,
            public: secret.verifying_key().to_bytes().to_vec(),
        };
        let digest = HashValue::sha3_256_of(b"checkpoint");
        let signature: Signature<Sha2_192s> = secret.sign(digest.as_ref());
        let mut share = Share {
            binding: keys[0].private_key().sign(&identity).unwrap(),
            identity,
            digest,
            signature: signature.to_bytes().to_vec(),
        };
        assert_eq!(share.signature.len(), 16224);
        share.verify(author, &epoch, genesis).unwrap();
        assert!(share.verify(keys[1].author(), &epoch, genesis).is_err());
        assert!(share.verify(author, &epoch, digest).is_err());
        share.digest = HashValue::zero();
        assert!(share.verify(author, &epoch, genesis).is_err());
        share.digest = digest;
        share.identity.epoch = 4;
        assert!(share.verify(author, &epoch, genesis).is_err());
    }
}
