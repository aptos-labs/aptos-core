// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Reliable dissemination of immutable, content-addressed signing windows.
//! Senders retry until each validator acknowledges installation. A validator
//! missing a referenced window can also fetch the signed copy from a peer.
use crate::{network::NetworkSender, network_interface::ConsensusMsg};
use aptos_crypto::bls12381;
use aptos_types::{
    consensus_signature::wots::{lookup, missing, Manifest, WotsSigningKey},
    epoch_state::EpochState,
    PeerId,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

pub(crate) type Inbox = mpsc::Sender<(PeerId, Message)>;
type Id = [u8; 32];
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Message {
    Publish(Box<Manifest>),
    Ack(Id),
    Probe(Id),
    Fetch(Id),
}
impl Message {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Publish(_) => "WotsManifest",
            Self::Probe(_) => "WotsProbe",
            Self::Ack(_) => "WotsAck",
            Self::Fetch(_) => "WotsFetch",
        }
    }

    fn wire(self) -> ConsensusMsg {
        ConsensusMsg::WotsKeys(Box::new(self))
    }
}

pub fn start(
    network: NetworkSender,
    epoch: &EpochState,
    key: &bls12381::PrivateKey,
) -> mpsc::Sender<(PeerId, Message)> {
    let signer = WotsSigningKey::from_private(key);
    let current_epoch = epoch.epoch;
    signer.start_epoch(current_epoch);
    let validators = epoch.verifier.clone();
    let peers: Vec<_> = validators
        .get_ordered_account_addresses_iter()
        .filter(|p| *p != network.author())
        .collect();
    let (tx, mut rx) = mpsc::channel::<(PeerId, Message)>(1024);
    tokio::spawn(async move {
        let mut pending = HashMap::<Id, (Instant, HashSet<PeerId>)>::new();
        let mut announced = HashSet::new();
        let mut tick = tokio::time::interval(Duration::from_millis(25));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut next_fetch = Instant::now();
        loop {
            let item = tokio::select! {
                _ = tick.tick() => None,
                received = rx.recv() => match received {
                    Some(item) => Some(item),
                    None => break,
                },
            };
            if let Some((peer, msg)) = item {
                if validators.get_voting_power(&peer).is_none() {
                    continue;
                }
                match msg {
                    Message::Probe(id) => {
                        let reply = if lookup(&id).is_some() {
                            Message::Ack(id)
                        } else {
                            Message::Fetch(id)
                        };
                        network.send(reply.wire(), vec![peer]).await;
                    },
                    Message::Ack(id) => {
                        if let Some((_, waiting)) = pending.get_mut(&id) {
                            waiting.remove(&peer);
                            if waiting.is_empty() {
                                pending.remove(&id);
                            }
                        }
                    },
                    Message::Fetch(id) => {
                        if let Some(batch) = lookup(&id) {
                            network
                                .send(Message::Publish(Box::new((*batch).clone())).wire(), vec![
                                    peer,
                                ])
                                .await;
                        }
                    },
                    Message::Publish(batch) => {
                        let Some(owner) =
                            validators
                                .get_ordered_account_addresses_iter()
                                .find_map(|author| {
                                    validators
                                        .get_public_key(&author)
                                        .filter(|pk| pk == batch.owner())
                                })
                        else {
                            continue;
                        };
                        if let Ok(Ok(id)) =
                            tokio::task::spawn_blocking(move || batch.install(&owner)).await
                        {
                            network.send(Message::Ack(id).wire(), vec![peer]).await;
                        }
                    },
                }
                continue;
            }
            let now = Instant::now();
            for id in signer.published() {
                if !announced.insert(id) {
                    continue;
                }
                if let Some(batch) = lookup(&id) {
                    // Old batches may still be needed by state sync across an epoch change.
                    // Start with a probe for those, never a full rebroadcast.
                    let message = if batch.epoch() == current_epoch {
                        Message::Publish(Box::new((*batch).clone()))
                    } else {
                        Message::Probe(id)
                    };
                    network.broadcast_without_self(message.wire());
                    pending.insert(
                        id,
                        (
                            now + Duration::from_secs(2),
                            peers.iter().copied().collect(),
                        ),
                    );
                }
            }
            for (id, (due, waiting)) in &mut pending {
                if now >= *due {
                    network
                        .send(
                            Message::Probe(*id).wire(),
                            waiting.iter().copied().collect(),
                        )
                        .await;
                    *due = now + Duration::from_secs(2);
                }
            }
            if now >= next_fetch && !peers.is_empty() {
                next_fetch = now + Duration::from_millis(250);
                // Sample independently so a fixed set of missing IDs cannot
                // cause a request to cycle through only a subset of validators.
                for id in missing() {
                    let index = rand::random::<usize>() % peers.len();
                    network
                        .send(Message::Fetch(id).wire(), vec![peers[index]])
                        .await;
                }
            }
        }
    });
    tx
}
