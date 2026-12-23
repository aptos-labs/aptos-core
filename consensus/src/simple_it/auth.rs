// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Per-message authentication in pinned mode. The validator network still
//! provides transport. A peer ID alone never authorizes a pinned message.
use super::{Author, Body, EpochState, HashValue, Message};
use anyhow::{ensure, Context, Result};
use aptos_types::ml_dsa::{MlDsa65PrivateKey, MlDsa65PublicKey, MlDsa65Signature};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::Path,
};

pub(super) struct Auth {
    author: Author,
    pub(super) domain: HashValue,
    pub(super) commitment: HashValue,
    signer: MlDsa65PrivateKey,
    public: BTreeMap<Author, MlDsa65PublicKey>,
}

impl Auth {
    pub(super) fn load(
        root: &Path,
        author: Author,
        epoch: &EpochState,
        genesis: HashValue,
        interval: u64,
        checkpoint_keys: &BTreeMap<Author, Vec<u8>>,
    ) -> Result<Self> {
        let dir = root.join(epoch.epoch.to_string());
        let public: BTreeMap<Author, MlDsa65PublicKey> =
            bcs::from_bytes(&fs::read(dir.join("message-validators.bcs"))?)?;
        ensure!(
            public.len() == epoch.verifier.len()
                && public.keys().eq(checkpoint_keys.keys())
                && public.values().collect::<HashSet<_>>().len() == public.len(),
            "mismatched or duplicate message keys"
        );
        let mut file = fs::File::open(dir.join("message.seed"))?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file() && meta.len() == 32,
            "invalid ML-DSA seed file"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                meta.permissions().mode() & 0o077 == 0,
                "ML-DSA seed must be owner-only"
            );
        }
        let mut seed = [0; 32];
        file.read_exact(&mut seed)?;
        let signer = MlDsa65PrivateKey::from_seed(&seed);
        seed.fill(0);
        ensure!(
            public.get(&author) == Some(signer.public_key()),
            "wrong message signing key"
        );
        let domain = HashValue::sha3_256_of(&bcs::to_bytes(&(
            b"APTOS::SimpleItMessageDomain::v1",
            epoch,
            genesis,
            interval,
            checkpoint_keys,
            &public,
        ))?);
        Ok(Self {
            author,
            domain,
            commitment: super::registry::commitment(
                epoch.epoch,
                interval,
                checkpoint_keys,
                &public,
            )?,
            signer,
            public,
        })
    }

    fn statement(&self, peer: Author, epoch: u64, round: u64, body: &Body) -> Result<Vec<u8>> {
        Ok(bcs::to_bytes(&(
            b"APTOS::SimpleItMessage::v1",
            self.domain,
            peer,
            epoch,
            round,
            body,
        ))?)
    }

    pub(super) fn sign(&self, epoch: u64, round: u64, body: &Body) -> Result<MlDsa65Signature> {
        self.signer
            .sign_arbitrary_message(&self.statement(self.author, epoch, round, body)?)
    }

    pub(super) fn verify(&self, peer: Author, msg: &Message) -> Result<()> {
        let sig = msg
            .signature
            .as_ref()
            .context("unsigned Simple-IT message")?;
        let key = self.public.get(&peer).context("unknown Simple-IT signer")?;
        sig.verify_arbitrary_msg(&self.statement(peer, msg.epoch, msg.round, &msg.body)?, key)
    }
}

#[cfg(all(unix, feature = "failpoints"))]
pub(super) fn provision(nodes: &[(Author, std::path::PathBuf)], epoch: u64) -> Result<()> {
    use rand::RngCore;
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let mut public = BTreeMap::new();
    for (peer, dir) in nodes {
        fs::create_dir_all(dir.join("safety"))?;
        let mut seed = [0; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        let signer = MlDsa65PrivateKey::from_seed(&seed);
        public.insert(*peer, signer.public_key().clone());
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(epoch.to_string()).join("message.seed"))?
            .write_all(&seed)?;
        seed.fill(0);
    }
    let bytes = bcs::to_bytes(&public)?;
    for (_, dir) in nodes {
        fs::File::create_new(dir.join(epoch.to_string()).join("message-validators.bcs"))?
            .write_all(&bytes)?;
    }
    Ok(())
}

#[cfg(all(test, unix, feature = "failpoints"))]
mod tests {
    use super::*;
    use crate::simple_it::round::Signal;
    use aptos_types::validator_verifier::random_validator_verifier;
    #[test]
    fn pinned_messages_bind_identity_committee_genesis_epoch_round_and_body() {
        let root = tempfile::tempdir().unwrap();
        let (validators, verifier) = random_validator_verifier(4, None, true);
        let epoch = EpochState::new(7, verifier);
        let nodes = validators
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let dir = root.path().join(i.to_string());
                fs::create_dir_all(dir.join("7")).unwrap();
                (v.author(), dir)
            })
            .collect::<Vec<_>>();
        provision(&nodes, 7).unwrap();
        let genesis = HashValue::random();
        let mut keys = nodes
            .iter()
            .map(|(p, _)| (*p, vec![1]))
            .collect::<BTreeMap<_, _>>();
        let load = |i: usize, g, registry: &BTreeMap<Author, Vec<u8>>| {
            Auth::load(&nodes[i].1, nodes[i].0, &epoch, g, 8, registry).unwrap()
        };
        let sender = load(0, genesis, &keys);
        let receiver = load(1, genesis, &keys);
        let author = nodes[0].0;
        let body = Body::Vote(Signal::Commit);
        let signature = Some(sender.sign(7, 24, &body).unwrap());
        let msg = Message {
            epoch: 7,
            round: 24,
            body,
            signature,
        };
        let msg: Message = bcs::from_bytes(&bcs::to_bytes(&msg).unwrap()).unwrap();
        receiver.verify(author, &msg).unwrap();
        assert!(receiver.verify(nodes[2].0, &msg).is_err());
        assert!(load(1, HashValue::random(), &keys)
            .verify(author, &msg)
            .is_err());
        keys.insert(nodes[3].0, vec![2]);
        assert!(load(1, genesis, &keys).verify(author, &msg).is_err());
        for other in [
            Message {
                epoch: 8,
                ..msg.clone()
            },
            Message {
                round: 25,
                ..msg.clone()
            },
            Message {
                body: Body::Vote(Signal::Timeout),
                ..msg.clone()
            },
            Message {
                body: Body::Replay,
                ..msg.clone()
            },
            Message {
                signature: None,
                ..msg.clone()
            },
        ] {
            assert!(receiver.verify(author, &other).is_err());
        }
    }
}
