// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use super::*;
use std::collections::VecDeque;

pub(super) const BATCH: u8 = 8;

#[derive(Default)]
pub(super) struct Buffer {
    queue: VecDeque<(Author, Message, usize)>,
    bytes: usize,
    senders: HashMap<Author, usize>,
}

impl Buffer {
    pub(super) fn push(&mut self, peer: Author, msg: Message, tip: u64) {
        let distance = msg.round.saturating_sub(tip);
        if distance == 0
            || distance > WINDOW
            || !matches!(
                msg.body,
                Body::Vote(_)
                    | Body::Proposal(_)
                    | Body::Data(_)
                    | Body::ReplayVotes(_)
                    | Body::History(..)
                    | Body::Decision(_)
                    | Body::Checkpoint(_)
            )
        {
            return;
        }
        let Ok(size) = bcs::serialized_size(&msg) else {
            return;
        };
        if self.queue.len() >= 4096
            || self.bytes.saturating_add(size) > 32 * 1024 * 1024
            || self.senders.get(&peer).copied().unwrap_or_default() >= 256
        {
            count("sync_buffer_full");
            return;
        }
        self.bytes += size;
        *self.senders.entry(peer).or_default() += 1;
        self.queue.push_back((peer, msg, size));
        count("sync_buffered");
    }

    pub(super) async fn next(
        &mut self,
        rx: &mut mpsc::Receiver<(Author, Message)>,
    ) -> Option<(Author, Message)> {
        if let Some((p, m, n)) = self.queue.pop_front() {
            self.bytes -= n;
            *self.senders.get_mut(&p).expect("queued sender") -= 1;
            count("sync_buffer_drained");
            Some((p, m))
        } else {
            rx.recv().await
        }
    }
}

impl Engine {
    pub(super) fn authenticate(&self, peer: Author, msg: &Message) -> Result<()> {
        ensure!(
            msg.epoch == self.epoch.epoch && msg.round > 0 && self.peers.contains(&peer),
            "wrong message domain"
        );
        if let Some(auth) = &self.journal.auth {
            auth.verify(peer, msg)?;
        } else {
            ensure!(msg.signature.is_none(), "unexpected pinned message");
        }
        Ok(())
    }

    /// A scoped transfer future has exclusive access to the old pipeline.
    /// Poll ingress concurrently without running any voting transition.
    /// Stop drains the in-flight database operation without enabling sends.
    pub(super) async fn transfer(
        &self,
        plan: &SyncPlan,
        rx: &mut mpsc::Receiver<(Author, Message)>,
        stop: &mut oneshot::Receiver<oneshot::Sender<()>>,
        buffer: &mut Buffer,
    ) -> bool {
        let tip = plan.root.commit_cert.commit_info().round();
        loop {
            let work = self
                .store
                .sync_simple_it(&plan.root, &plan.window, self.journal.clone());
            tokio::pin!(work);
            let result = loop {
                tokio::select! {
                    biased;
                    close=&mut *stop=>{
                        let _=work.await;
                        if let Ok(ack)=close {let _=ack.send(());}
                        return false;
                    },
                    result=&mut work=>break result,
                    received=rx.recv()=>{
                        let Some((peer,msg))=received else {let _=work.await;return false;};
                        if msg.round>tip && msg.round<=tip.saturating_add(WINDOW)
                            && self.authenticate(peer,&msg).is_ok(){
                            buffer.push(peer,msg,tip);
                        }
                    }
                }
            };
            match result {
                Ok(()) => return true,
                Err(e) => {
                    count("state_sync_retry");
                    warn!(error=?e,"[SimpleIT] retrying certified state sync");
                },
            }
            let delay = tokio::time::sleep(Duration::from_secs(1));
            tokio::pin!(delay);
            loop {
                tokio::select! {
                    biased;
                    close=&mut *stop=>{
                        if let Ok(ack)=close {let _=ack.send(());}
                        return false;
                    },
                    _=&mut delay=>break,
                    received=rx.recv()=>{
                        let Some((peer,msg))=received else {return false;};
                        if msg.round>tip && msg.round<=tip.saturating_add(WINDOW)
                            && self.authenticate(peer,&msg).is_ok(){
                            buffer.push(peer,msg,tip);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn receive_vote(&mut self, peer: Author, r: u64, s: Signal) {
        if let Some(reply) =
            self.slots
                .entry(r)
                .or_default()
                .state
                .receive(peer, s, &self.epoch.verifier)
        {
            self.cast(r, reply);
        }
    }

    pub(super) async fn reply_range(&mut self, peer: Author, r: u64, n: u8) -> Result<()> {
        ensure!((1..=BATCH).contains(&n), "invalid replay range");
        if self
            .last_range
            .get(&peer)
            .is_some_and(|t| t.elapsed() < Duration::from_millis(200))
        {
            return Ok(());
        }
        self.last_range.insert(peer, Instant::now());
        let mut batch = Vec::new();
        for offset in 0..n {
            let k = r
                .checked_add(u64::from(offset))
                .ok_or_else(|| anyhow::anyhow!("round overflow"))?;
            if let Some(sent) = self.journal.signals(k)? {
                batch.push((k, sent));
            }
        }
        if !batch.is_empty() {
            self.net
                .send(self.wire(r, Body::ReplayVotes(batch)), vec![peer])
                .await;
            count("replay_batch_sent");
        }
        Ok(())
    }
}

pub(super) fn valid_batch(start: u64, rows: &[(u64, Vec<Signal>)]) -> bool {
    !rows.is_empty()
        && rows.len() <= BATCH as usize
        && rows.windows(2).all(|p| p[0].0 < p[1].0)
        && rows.iter().all(|(k, s)| {
            *k >= start && *k - start < u64::from(BATCH) && (1..=4).contains(&s.len())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_malformed_ranges_before_processing_any_row() {
        let row = |r| (r, vec![Signal::Timeout]);
        assert!(valid_batch(10, &[row(10), row(17)]));
        assert!(valid_batch(u64::MAX, &[row(u64::MAX)]));
        assert!(!valid_batch(10, &[]));
        for rows in [
            vec![row(9)],
            vec![row(18)],
            vec![row(11), row(11)],
            vec![row(12), row(11)],
            vec![(10, vec![])],
            vec![(10, vec![Signal::Timeout; 5])],
        ] {
            assert!(!valid_batch(10, &rows));
        }
    }

    #[tokio::test]
    async fn inbox_filters_and_releases_sender_and_byte_budgets() {
        let mut b = Buffer::default();
        let msg = |round| Message {
            epoch: 1,
            round,
            body: Body::Vote(Signal::Timeout),
            signature: None,
        };
        b.push(Author::ONE, msg(3), 3);
        b.push(Author::ONE, msg(4 + WINDOW), 3);
        b.push(
            Author::ONE,
            Message {
                body: Body::Replay,
                ..msg(4)
            },
            3,
        );
        assert!(b.queue.is_empty());
        for _ in 0..257 {
            b.push(Author::ONE, msg(4), 3);
        }
        assert_eq!(b.queue.len(), 256);
        b.push(Author::ZERO, msg(5), 3);
        let (_tx, mut rx) = mpsc::channel(1);
        for _ in 0..256 {
            assert_eq!(b.next(&mut rx).await.unwrap().1.round, 4);
        }
        assert_eq!(b.next(&mut rx).await.unwrap().1.round, 5);
        assert_eq!(b.bytes, 0);
        assert_eq!(b.senders[&Author::ONE], 0);
        b.bytes = 32 * 1024 * 1024;
        b.push(Author::ONE, msg(4), 3);
        assert!(b.queue.is_empty());
    }
}
