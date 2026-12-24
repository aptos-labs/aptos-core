// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Forge checkpoint signing and collection. Independently pinned SLH keys
//! are optional. All shares also carry a validator BLS binding.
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
    collections::{BTreeMap, BTreeSet, HashMap},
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
    point: super::journal::Point,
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

pub(super) struct Entropy;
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

/// Optional locally provisioned public registry. An empty or incomplete
/// registry is an error, never a reason to fall back to peer-supplied keys.
pub(super) struct Keys {
    pub(super) registry: Option<BTreeMap<Author, Vec<u8>>>,
    signer: Option<Arc<SigningKey<Sha2_192s>>>,
}

impl Keys {
    pub(super) fn load(
        dir: Option<&std::path::Path>,
        author: Author,
        epoch: &EpochState,
    ) -> Result<Self> {
        let Some(dir) = dir else {
            return Ok(Self {
                registry: None,
                signer: None,
            });
        };
        let dir = dir.join(epoch.epoch.to_string());
        let registry: BTreeMap<Author, Vec<u8>> =
            bcs::from_bytes(&std::fs::read(dir.join("validators.bcs"))?)?;
        ensure!(
            registry.len() == epoch.verifier.len()
                && registry.values().collect::<BTreeSet<_>>().len() == registry.len(),
            "incomplete or duplicate SLH-DSA registry"
        );
        for (peer, pk) in &registry {
            ensure!(
                epoch.verifier.get_voting_power(peer).is_some()
                    && VerifyingKey::<Sha2_192s>::try_from(pk.as_slice()).is_ok(),
                "invalid checkpoint registry member"
            );
        }
        let mut file = std::fs::File::open(dir.join("signing.key"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                file.metadata()?.permissions().mode() & 0o077 == 0,
                "SLH-DSA secret key must be owner-only"
            );
        }
        use std::io::Read;
        ensure!(
            file.metadata()?.is_file() && file.metadata()?.len() == 96,
            "expected SLH-DSA-SHA2-192s key"
        );
        let mut bytes = [0u8; 96];
        file.read_exact(&mut bytes)?;
        let result = SigningKey::<Sha2_192s>::try_from(bytes.as_slice());
        bytes.fill(0);
        let signer = result.map_err(|_| anyhow::anyhow!("invalid SLH-DSA secret key"))?;
        ensure!(
            registry.get(&author) == Some(&signer.verifying_key().to_bytes().to_vec()),
            "SLH-DSA key mismatch"
        );
        let challenge = b"aptos::simple_it::key_self_test";
        let sig: Signature<Sha2_192s> = signer.sign(challenge);
        ensure!(
            signer.verifying_key().verify(challenge, &sig).is_ok(),
            "SLH-DSA self-test failed"
        );
        Ok(Self {
            registry: Some(registry),
            signer: Some(Arc::new(signer)),
        })
    }

    fn check(&self, s: &Share) -> Result<()> {
        if let Some(registry) = &self.registry {
            ensure!(
                registry.get(&s.identity.author) == Some(&s.identity.public),
                "unregistered SLH-DSA key"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Certificate {
    pub(super) point: super::journal::Point,
    ledger: LedgerInfo,
    shares: Vec<Share>,
}

impl Certificate {
    #[cfg(test)]
    pub(super) fn test(ledger: LedgerInfo) -> Self {
        Self {
            point: super::journal::Point {
                height: 1,
                digest: HashValue::zero(),
            },
            ledger,
            shares: vec![],
        }
    }

    pub(super) fn verify(
        &self,
        target: &LedgerInfo,
        epoch: &EpochState,
        genesis: HashValue,
        keys: &Keys,
    ) -> Result<()> {
        ensure!(
            self.ledger == *target && target.epoch() == epoch.epoch,
            "wrong checkpoint target"
        );
        let expected = SimpleItCheckpoint {
            point: self.point,
            genesis,
            ledger: target.clone(),
        }
        .hash();
        ensure!(
            !self.shares.is_empty() && self.shares.len() <= epoch.verifier.len(),
            "wrong checkpoint size"
        );
        let mut authors = BTreeSet::new();
        for s in &self.shares {
            ensure!(
                authors.insert(s.identity.author) && s.digest == expected,
                "duplicate or mismatched checkpoint share"
            );
            keys.check(s)?;
            s.verify(s.identity.author, epoch, genesis)?;
        }
        epoch.verifier.check_voting_power(authors.iter(), true)?;
        Ok(())
    }
}

pub(super) enum Event {
    Receive(Author, u64, Share),
}

pub(super) fn collectors(
    peers: &[Author],
    verifier: &aptos_types::validator_verifier::ValidatorVerifier,
    round: u64,
) -> Vec<Author> {
    let n = peers.len();
    let start = (round % n as u64) as usize;
    let mut selected = vec![];
    let mut power = 0u128;
    for i in 0..n {
        let peer = peers[super::rules::collector(start, i, n)];
        power += u128::from(
            verifier
                .get_voting_power(&peer)
                .expect("validated committee"),
        );
        selected.push(peer);
        if super::rules::relay(power, verifier.total_voting_power(), true) {
            break;
        }
    }
    selected
}

pub(super) async fn run(
    epoch: Arc<EpochState>,
    genesis: HashValue,
    key: Arc<bls12381::PrivateKey>,
    net: Arc<NetworkSender>,
    mut rx: mpsc::Receiver<Event>,
    interval: u64,
    journal: Arc<super::Journal>,
) {
    let author = net.author();
    let peers = epoch.verifier.get_ordered_account_addresses();

    let epoch_number = epoch.epoch;
    // SLH-DSA is stateless. Share one immutable epoch key across three
    // blocking jobs. Queue digests only and retain a whole catch-up window.
    let retained = (super::HISTORY as u64).div_ceil(interval).max(64) as usize;
    let configured = journal.keys.signer.clone();
    let Ok(Some((key, identity, binding))) = tokio::task::spawn_blocking(move || {
        let secret =
            configured.unwrap_or_else(|| Arc::new(SigningKey::<Sha2_192s>::new(&mut Entropy)));
        let identity = SimpleItIdentity {
            author,
            epoch: epoch_number,
            genesis,
            public: secret.verifying_key().to_bytes().to_vec(),
        };
        let binding = key.sign(&identity).ok()?;
        Some((secret, identity, binding))
    })
    .await
    else {
        count("binding_failed");
        return;
    };
    let mut active = BTreeSet::new();
    let mut signing = tokio::task::JoinSet::new();
    let mut votes: BTreeMap<u64, HashMap<Author, Share>> = BTreeMap::new();
    let restore = journal.clone();
    let committee = peers.clone();
    let verifier = epoch.verifier.clone();
    let prior = tokio::task::spawn_blocking(move || {
        restore.unfinished_shares(retained, |r| {
            collectors(&committee, &verifier, r).contains(&author)
        })
    })
    .await
    .expect("checkpoint recovery task failed")
    .expect("checkpoint recovery read failed");
    for (r, share) in prior {
        votes.entry(r).or_default().insert(author, share);
        count("collector_restored");
    }
    let mut certified = BTreeSet::new();
    let mut scan = true;
    let mut retry = tokio::time::interval(std::time::Duration::from_secs(2));
    retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut cursor = 0u64;
    loop {
        if scan && active.len() < 3 && !journal.paused.load(std::sync::atomic::Ordering::Acquire) {
            scan = false;
            for ledger in journal.pending(3).expect("checkpoint outbox read failed") {
                let round = ledger.round();
                if !active.insert(round) {
                    continue;
                }
                let point = journal.point(round).expect("missing checkpoint prefix");
                let digest = SimpleItCheckpoint {
                    genesis,
                    ledger,
                    point,
                }
                .hash();
                count("committed");
                let secret = key.clone();
                signing.spawn_blocking(move || {
                    let timer = PQ_CHECKPOINT_SIGN_SECONDS.start_timer();
                    let signature: Signature<Sha2_192s> = secret.sign(digest.as_ref());
                    timer.observe_duration();
                    (round, digest, signature.to_bytes().to_vec())
                });
            }
        }
        let r = tokio::select! {
            _=retry.tick() => {
                // Request one incomplete checkpoint at a time, rotating
                // across the retained vote sets. Never manufacture shares.
                let next = votes.range((std::ops::Bound::Excluded(cursor),std::ops::Bound::Unbounded))
                    .next().or_else(||votes.first_key_value());
                if let Some((&round,known))=next {
                    cursor=round;
                    if journal.read::<LedgerInfo>(super::journal::LEDGER,round).is_ok_and(|li|li.is_some()) {
                        let missing=peers.iter().copied().filter(|p|*p!=author && !known.contains_key(p)).collect::<Vec<_>>();
                        if !missing.is_empty(){
                            net.send(Message::wire(&journal,epoch_number,round,Body::RequestShare),missing).await;
                        }
                    }
                }
                continue;
            },
            _=journal.wake.notified(), if active.len() < 3 => {scan=true;continue;},
            result = signing.join_next(), if !signing.is_empty() => {
                let Some(Ok((round,digest,signature))) = result else {
                    count("sign_failed");
                    return;
                };
                active.remove(&round);
                scan=true;
                let share = Share { identity: identity.clone(), binding: binding.clone(), digest, signature };
                journal.complete(round,&share).expect("checkpoint outbox completion failed");
                count("signed");
                let recipients = collectors(&peers,&epoch.verifier,round);
                net.send(Message::wire(&journal,epoch_number,round,Body::Checkpoint(Box::new(share.clone()))),
                         recipients.iter().copied().filter(|p| *p!=author).collect()).await;
                if recipients.contains(&author) && !certified.contains(&round) {
                    votes.entry(round).or_default().insert(author,share);
                }
                round
            },
            event = rx.recv() => match event {
                None => break,
                Some(Event::Receive(peer,r,share)) => {
                    if !collectors(&peers,&epoch.verifier,r).contains(&author) || certified.contains(&r)
                        ||votes.get(&r).is_some_and(|v|v.contains_key(&peer)){continue;}
                    let verifier = epoch.clone();
                    let keys = journal.keys.clone();
                    let Ok(Some(share)) = tokio::task::spawn_blocking(move || keys.check(&share)
                        .and_then(|_|share.verify(peer,&verifier,genesis)).ok().map(|_|share)).await else {
                        count("vote_invalid"); continue;
                    };
                    votes.entry(r).or_default().insert(peer,share);
                    r
                },
            }
        };
        if let Some(shares) = votes.get(&r) {
            if !certified.contains(&r)
                && epoch
                    .verifier
                    .check_voting_power(shares.keys(), true)
                    .is_ok()
            {
                if let Ok(Some(ledger)) = journal.read::<LedgerInfo>(super::journal::LEDGER, r) {
                    let Ok(point) = journal.point(r) else {
                        continue;
                    };
                    let d = SimpleItCheckpoint {
                        point,
                        genesis,
                        ledger: ledger.clone(),
                    }
                    .hash();
                    let mut power = 0u128;
                    let mut matching = vec![];
                    for (peer, share) in shares.iter().filter(|(_, s)| s.digest == d) {
                        power += u128::from(
                            epoch
                                .verifier
                                .get_voting_power(peer)
                                .expect("verified signer"),
                        );
                        matching.push(share.clone());
                        if power >= epoch.verifier.quorum_voting_power() {
                            break;
                        }
                    }
                    if power >= epoch.verifier.quorum_voting_power() {
                        let cert = Certificate {
                            point,
                            ledger,
                            shares: matching,
                        };
                        journal
                            .put(super::journal::CHECKPOINT, r, &cert)
                            .expect("checkpoint persistence failed");
                        votes.remove(&r);
                        certified.insert(r);
                        count("certified");
                    }
                }
            }
        }
        while votes.len() > retained {
            votes.pop_first();
        }
        while certified.len() > retained {
            certified.pop_first();
        }
    }
}

/// Create disposable keys in a private local smoke-test directory only.
/// Real validators must never share a provisioning process or a secret store.
#[cfg(all(unix, feature = "failpoints"))]
pub fn provision_swarm_epoch(nodes: &[(Author, std::path::PathBuf)], epoch: u64) -> Result<()> {
    use std::{fs, io::Write, os::unix::fs::OpenOptionsExt};
    let mut registry = BTreeMap::new();
    for (peer, dir) in nodes {
        let dir = dir.join(epoch.to_string());
        fs::create_dir_all(&dir)?;
        let sk = SigningKey::<Sha2_192s>::new(&mut Entropy);
        ensure!(
            registry
                .insert(*peer, sk.verifying_key().to_bytes().to_vec())
                .is_none(),
            "duplicate validator"
        );
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join("signing.key"))?;
        file.write_all(sk.to_bytes().as_slice())?;
    }
    let bytes = bcs::to_bytes(&registry)?;
    for (_, dir) in nodes {
        fs::File::create_new(dir.join(epoch.to_string()).join("validators.bcs"))?
            .write_all(&bytes)?;
    }
    super::auth::provision(nodes, epoch)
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

    #[cfg(all(unix, feature = "failpoints"))]
    #[test]
    fn pinned_startup_rejects_missing_changed_or_exposed_keys() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let (validators, verifier) = random_validator_verifier(4, None, true);
        let epoch = EpochState::new(4, verifier);
        let root = tempfile::tempdir().unwrap();
        let nodes = validators
            .iter()
            .enumerate()
            .map(|(i, signer)| (signer.author(), root.path().join(i.to_string())))
            .collect::<Vec<_>>();
        let (author, dir) = &nodes[0];
        let load = || Keys::load(Some(dir), *author, &epoch);
        assert!(load().is_err());
        provision_swarm_epoch(&nodes, epoch.epoch).unwrap();
        let registry = load().unwrap().registry.unwrap();
        assert!(Keys::load(Some(dir), nodes[1].0, &epoch).is_err());
        let secret = dir.join("4/signing.key");
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load().is_err());
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
        let file = dir.join("4/validators.bcs");
        let mut changed = registry.clone();
        changed.remove(&nodes[1].0);
        fs::write(&file, bcs::to_bytes(&changed).unwrap()).unwrap();
        assert!(load().is_err());
        changed.insert(nodes[1].0, registry[author].clone());
        fs::write(&file, bcs::to_bytes(&changed).unwrap()).unwrap();
        assert!(load().is_err());
        fs::write(&file, bcs::to_bytes(&registry).unwrap()).unwrap();
        fs::write(&secret, [0u8; 95]).unwrap();
        assert!(load().is_err());
    }

    #[test]
    fn independent_registry_and_exact_ledger_quorum() {
        use aptos_types::block_info::BlockInfo;
        let (validators, verifier) = random_validator_verifier(4, None, true);
        let epoch = EpochState::new(7, verifier);
        let genesis = HashValue::random();
        let ledger = LedgerInfo::new(
            BlockInfo::new(
                7,
                33,
                HashValue::random(),
                HashValue::random(),
                300,
                123,
                None,
            ),
            HashValue::zero(),
        );
        let point = super::super::journal::Point {
            height: 31,
            digest: HashValue::random(),
        };
        let digest = SimpleItCheckpoint {
            point,
            genesis,
            ledger: ledger.clone(),
        }
        .hash();
        let mut shares = vec![];
        let mut registry = BTreeMap::new();
        for validator in &validators {
            let secret = SigningKey::<Sha2_192s>::new(&mut Entropy);
            let identity = SimpleItIdentity {
                author: validator.author(),
                epoch: 7,
                genesis,
                public: secret.verifying_key().to_bytes().to_vec(),
            };
            registry.insert(identity.author, identity.public.clone());
            if shares.len() < 3 {
                let signature: Signature<Sha2_192s> = secret.sign(digest.as_ref());
                shares.push(Share {
                    binding: validator.private_key().sign(&identity).unwrap(),
                    identity,
                    digest,
                    signature: signature.to_bytes().to_vec(),
                });
            }
        }
        let mut keys = Keys {
            registry: Some(registry),
            signer: None,
        };
        let cert = Certificate {
            point,
            ledger: ledger.clone(),
            shares,
        };
        cert.verify(&ledger, &epoch, genesis, &keys).unwrap();
        let mut changed = cert.clone();
        changed.point.height += 1;
        assert!(changed.verify(&ledger, &epoch, genesis, &keys).is_err());
        let dir = tempfile::tempdir().unwrap();
        let journal = super::super::Journal::test(dir.path());
        journal.complete(33, &cert.shares[0]).unwrap();
        drop(journal);
        let journal = super::super::Journal::test(dir.path());
        assert!(journal.unfinished_shares(10, |_| false).unwrap().is_empty());
        let restored = journal.unfinished_shares(10, |r| r == 33).unwrap();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].1.digest, digest);
        journal
            .put(super::super::journal::CHECKPOINT, 33, &cert)
            .unwrap();
        assert!(journal.unfinished_shares(10, |_| true).unwrap().is_empty());
        use aptos_types::validator_verifier::{ValidatorConsensusInfo, ValidatorVerifier};
        let weighted = |powers: [u64; 4]| {
            EpochState::new(
                7,
                ValidatorVerifier::new(
                    validators
                        .iter()
                        .zip(powers)
                        .map(|(v, power)| {
                            ValidatorConsensusInfo::new(v.author(), v.public_key(), power)
                        })
                        .collect(),
                ),
            )
        };
        let heavy = weighted([4, 4, 1, 1]);
        let light = weighted([1, 1, 1, 7]);
        let mut pair = cert.clone();
        pair.shares.truncate(2);
        pair.verify(&ledger, &heavy, genesis, &keys).unwrap();
        assert!(pair.verify(&ledger, &epoch, genesis, &keys).is_err());
        assert!(cert.verify(&ledger, &light, genesis, &keys).is_err());
        let peers = light.verifier.get_ordered_account_addresses();
        for r in 1..=4 {
            let selected = collectors(&peers, &light.verifier, r);
            assert_eq!(
                selected.len(),
                selected.iter().collect::<BTreeSet<_>>().len()
            );
            assert!(light
                .verifier
                .check_voting_power(selected.iter(), false)
                .is_ok());
            assert!(light
                .verifier
                .check_voting_power(selected[..selected.len() - 1].iter(), false)
                .is_err());
        }
        let mut bad = cert.clone();
        bad.shares[1] = bad.shares[0].clone();
        assert!(bad.verify(&ledger, &epoch, genesis, &keys).is_err());
        bad.shares.pop();
        assert!(bad.verify(&ledger, &epoch, genesis, &keys).is_err());
        let other = LedgerInfo::new(ledger.commit_info().clone(), HashValue::random());
        assert!(cert.verify(&other, &epoch, genesis, &keys).is_err());
        assert!(cert
            .verify(&ledger, &epoch, HashValue::random(), &keys)
            .is_err());
        keys.registry.as_mut().unwrap().insert(
            validators[0].author(),
            cert.shares[1].identity.public.clone(),
        );
        assert!(cert.verify(&ledger, &epoch, genesis, &keys).is_err());
    }
}
