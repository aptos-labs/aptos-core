// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Exhaustive one-receive refinement checks for n=4, f=1. Build pre-states
//! directly, independently of receive(), including unreachable combinations.
//! The two families have disjoint state. Check that each leaves the other
//! family's initial state unchanged.
use super::{Signal::*, *};

fn peer(i: usize) -> Author {
    Author::new([i as u8; 32])
}

fn votes(mut index: usize, values: [HashValue; 2]) -> [Option<HashValue>; 4] {
    std::array::from_fn(|_| {
        let digit = index % 3;
        index /= 3;
        values.get(digit).copied()
    })
}

fn as_map(values: [Option<HashValue>; 4]) -> HashMap<Author, HashValue> {
    values
        .into_iter()
        .enumerate()
        .filter_map(|(i, v)| v.map(|id| (peer(i), id)))
        .collect()
}

fn count(values: &[Option<HashValue>; 4], id: HashValue) -> usize {
    values.iter().filter(|&&v| v == Some(id)).count()
}

#[test]
fn all_four_peer_echo_ready_steps() {
    let values = [HashValue::zero(), HashValue::sha3_256_of(b"other")];
    for i in 0..81 * 81 {
        let echoes = votes(i / 81, values);
        let ready = votes(i % 81, values);
        let delivered = values.into_iter().find(|&v| count(&ready, v) >= 3);
        for sender in 0..4 {
            for id in values {
                for signal in [Echo(id), Ready(id)] {
                    for sent in [false, true] {
                        let mut r = Round {
                            echoes: as_map(echoes),
                            ready: as_map(ready),
                            delivered,
                            ..Round::default()
                        };
                        if sent {
                            assert!(r.record(Ready(values[1])));
                        }
                        let mut expected_echo = echoes;
                        let mut expected_ready = ready;
                        let (table, threshold) = if signal == Echo(id) {
                            (&mut expected_echo, 3)
                        } else {
                            (&mut expected_ready, 2)
                        };
                        let fresh = table[sender].is_none();
                        table[sender].get_or_insert(id);
                        let reply =
                            (fresh && !sent && count(table, id) >= threshold).then_some(Ready(id));
                        assert_eq!(r.receive(peer(sender), signal, 1), reply);
                        assert_eq!(r.echoes, as_map(expected_echo));
                        assert_eq!(r.ready, as_map(expected_ready));
                        assert_eq!(
                            r.delivered,
                            values.into_iter().find(|&v| count(&expected_ready, v) >= 3)
                        );
                        assert!(!r.disabled && !r.committed && !r.safe);
                        assert!(
                            r.commits.is_empty() && r.timeouts.is_empty() && r.accepts.is_empty()
                        );
                        assert_eq!(r.lock.contains(Action::Ready), sent);
                    }
                }
            }
        }
    }
}

fn as_set(mask: u16) -> HashSet<Author> {
    (0..4).filter(|i| mask & (1 << i) != 0).map(peer).collect()
}

#[test]
fn all_four_peer_commit_timeout_accept_steps() {
    for i in 0u16..4096 {
        let (c, t, a) = (i >> 8, (i >> 4) & 15, i & 15);
        for sender in 0..4 {
            for signal in [Commit, Timeout, Accept] {
                for sent in [false, true] {
                    let mut r = Round {
                        commits: as_set(c),
                        timeouts: as_set(t),
                        accepts: as_set(a),
                        disabled: a.count_ones() >= 3,
                        committed: c.count_ones() >= 3,
                        ..Round::default()
                    };
                    if sent {
                        assert!(r.record(Accept));
                    }
                    let (mut commit, mut timeout, mut accept) = (c, t, a);
                    let vote = 1 << sender;
                    let relay = match signal {
                        Commit => {
                            commit |= vote;
                            false
                        },
                        Timeout => {
                            timeout |= vote;
                            timeout.count_ones() >= 3
                        },
                        Accept => {
                            accept |= vote;
                            accept.count_ones() >= 2
                        },
                        _ => unreachable!(),
                    };
                    assert_eq!(
                        r.receive(peer(sender), signal, 1),
                        (relay && !sent).then_some(Accept)
                    );
                    assert_eq!(r.commits, as_set(commit));
                    assert_eq!(r.timeouts, as_set(timeout));
                    assert_eq!(r.accepts, as_set(accept));
                    assert_eq!(r.committed, commit.count_ones() >= 3);
                    assert_eq!(r.disabled, accept.count_ones() >= 3);
                    assert!(
                        r.echoes.is_empty()
                            && r.ready.is_empty()
                            && r.delivered.is_none()
                            && !r.safe
                    );
                    assert_eq!(r.lock.contains(Action::Accept), sent);
                }
            }
        }
    }
}

#[test]
fn reward_skew_and_incompatible_voting_power() {
    let check = |weights: &mut [u64]| {
        let total = weights.iter().copied().map(u128::from).sum::<u128>();
        rules::equivalent_quorums(weights, total * 2 / 3 + 1)
    };
    let mut forge = [100_000_000_000_000; 40];
    forge[5] += 1_141_552_511;
    assert!(check(&mut forge));
    assert!(check(&mut [u64::MAX; 4]));
    // The heaviest two alone suffice, or the lightest three fall short.
    assert!(!check(&mut [1, 1, 3, 3]));
    assert!(!check(&mut [2, 1, 1, 1]));
    assert!(!check(&mut [1, 1, 1, 0]));
    assert!(!check(&mut [1; 5]));
    assert!(!rules::equivalent_quorums(&mut [1; 4], 2));
}
