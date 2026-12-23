// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

//! Overlap the next leader's payload pull and broadcast with the current
//! broadcast. Only the actor can send a proposal or change a voting lock.
use super::*;

#[derive(Default)]
pub(super) struct Lookahead {
    pub(super) jobs: tokio::task::JoinSet<Result<BlockData>>,
    draft: Option<BlockData>,
    target: Option<u64>,
    optimistic: bool,
}

impl Lookahead {
    pub(super) fn cancel(&mut self) {
        if self.target.is_some() && self.optimistic {
            count("optimistic_discarded");
        }
        // Dropping the set also removes already completed, unconsumed
        // results. Aborting tasks alone leaves those results observable.
        *self = Self::default();
    }

    pub(super) fn advance(&mut self, round: u64, committed_locally: bool) {
        if !committed_locally || self.target != Some(round) {
            self.cancel();
        }
    }

    pub(super) fn complete(
        &mut self,
        result: Option<Result<Result<BlockData>, tokio::task::JoinError>>,
    ) {
        match result {
            Some(Ok(Ok(data))) if Some(data.round()) == self.target => self.draft = Some(data),
            other => {
                count(
                    if self.optimistic {
                        "optimistic_prepare_error"
                    } else {
                        "proposal_error"
                    },
                );
                debug!(result=?other, "[SimpleIT] payload generation failed");
                self.cancel();
            },
        }
    }
}

impl Engine {
    pub(super) fn can_elect_ahead(&self, r: u64) -> bool {
        self.reputation_lag
            .is_none_or(|lag| r.saturating_sub(lag) <= self.store.commit_root().round())
    }

    fn child_slot_free(&self, child: u64) -> bool {
        self.slots.get(&child).is_none_or(|s| {
            !s.proposed && !s.state.disabled && s.state.undecided() && s.state.can_echo()
        })
    }

    // The parent must extend the exact safe grandparent. Speculation never
    // recursively builds on an unconfirmed grandparent.
    fn candidate(&self, id: HashValue) -> Option<&Block> {
        let slot = self.slots.get(&self.current)?;
        let parent = slot.data.get(&id)?;
        let grandparent = self.current.checked_sub(1)?;
        (slot.state.undecided()
            && !slot.state.disabled
            && Self::due(parent)
            && parent.quorum_cert().certified_block().round() == grandparent
            && self.safe_parent(self.current, grandparent)
            && self.parent(grandparent)?.as_ref() == parent.quorum_cert())
        .then_some(parent)
    }

    pub(super) fn prepare_proposal(&mut self) {
        if self.lookahead.target.is_some() || self.store.vote_back_pressure() {
            return;
        }
        let r = self.current;
        let slot = &self.slots[&r];
        if !slot.started
            && self.child_slot_free(r)
            && self.leader.is_valid_proposer(self.net.author(), r)
        {
            let root = self.store.ordered_root().round();
            if let Some(p) = (root..r).rev().find(|&p| self.safe_parent(r, p)) {
                let parent = self.parent(p).expect("checked parent");
                self.slots.get_mut(&r).expect("current slot").started = true;
                let leader = self.leader.clone();
                let generator = self.generator.clone();
                self.lookahead.target = Some(r);
                self.lookahead
                    .jobs
                    .spawn(async move { generator.generate_on_parent(r, leader, parent).await });
                return;
            }
        }
        self.prepare_child();
    }

    fn prepare_child(&mut self) {
        let r = self.current;
        let Some(child) = r.checked_add(1) else {
            return;
        };
        let slot = &self.slots[&r];
        if !self.config.enable_optimistic_proposal_tx
            || slot.prepared_child
            || !self.child_slot_free(child)
            || slot.state.disabled
            || !slot.state.undecided()
            || self.generator.is_proposal_under_backpressure()
        {
            return;
        }
        let Some(id) = slot.state.sent.iter().find_map(|s| match s {
            Signal::Echo(id) => Some(*id),
            _ => None,
        }) else {
            return;
        };
        if !self.can_elect_ahead(child) {
            return;
        }
        if !self.leader.is_valid_proposer(self.net.author(), child) {
            self.slots.get_mut(&r).expect("current slot").prepared_child = true;
            return;
        }
        let Some(parent) = self.candidate(id) else {
            return;
        };
        let descriptor = self.descriptor(parent);
        let parent = parent.clone();
        self.slots.get_mut(&r).expect("candidate").prepared_child = true;
        let generator = self.generator.clone();
        let leader = self.leader.clone();
        self.lookahead.target = Some(child);
        self.lookahead.optimistic = true;
        self.lookahead.jobs.spawn(async move {
            generator
                .prepare_simple_it_child(&parent, descriptor, leader)
                .await
        });
        count("optimistic_prepared");
    }

    pub(super) fn publish_proposal(&mut self) -> Result<bool> {
        let Some(target) = self.lookahead.target else {
            return Ok(false);
        };
        let early = target > self.current;
        let slot = &self.slots[&self.current];
        if !self.child_slot_free(target)
            || (early && (!slot.state.undecided() || slot.state.disabled))
        {
            self.lookahead.cancel();
            return Ok(false);
        }
        let Some(draft) = self.lookahead.draft.as_ref() else {
            return Ok(false);
        };
        if self.store.vote_back_pressure() {
            return Ok(false);
        }
        let id = draft.parent_id();
        let parent = draft.quorum_cert().certified_block().round();
        if early {
            let Some(block) = self.candidate(id) else {
                self.lookahead.cancel();
                return Ok(false);
            };
            if !self.can_elect_ahead(target) || self.descriptor(block) != *draft.quorum_cert() {
                self.lookahead.cancel();
                return Ok(false);
            }
            // A READY for a different digest is possible after equivocation.
            if !rules::can_announce_child(
                self.current,
                parent,
                target,
                slot.state.undecided(),
                slot.state.disabled,
                slot.state.sent.contains(&Signal::Ready(id)),
                self.child_slot_free(target),
            ) {
                return Ok(false);
            }
        } else if target != self.current
            || !self.safe_parent(target, parent)
            || self.parent(parent).as_deref() != Some(draft.quorum_cert())
        {
            self.lookahead.cancel();
            return Ok(false);
        }
        let work = std::mem::take(&mut self.lookahead);
        self.proposal(
            self.net.author(),
            target,
            work.draft.expect("checked draft"),
        )?;
        count(
            if early {
                "optimistic_proposal"
            } else if work.optimistic {
                "prepared_proposal"
            } else {
                "regular_proposal"
            },
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_removes_completed_results_even_when_round_is_unchanged() {
        let mut work = Lookahead {
            target: Some(9),
            optimistic: true,
            ..Default::default()
        };
        let handle = work.jobs.spawn(async { anyhow::bail!("stale payload") });
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        work.advance(9, true);
        assert_eq!(work.target, Some(9));
        assert!(!work.jobs.is_empty());
        work.cancel();
        assert!(work.jobs.join_next().await.is_none());
        assert_eq!(work.target, None);
        for (round, voted) in [(9, false), (10, true), (10, false)] {
            work.target = Some(9);
            work.advance(round, voted);
            assert_eq!(work.target, None);
        }
    }

    #[test]
    fn only_ready_on_the_same_live_parent_permits_early_publication() {
        for mask in 0..16 {
            let open = mask & 1 != 0;
            let disabled = mask & 2 != 0;
            let ready = mask & 4 != 0;
            let free = mask & 8 != 0;
            for (parent, child) in [(7, 8), (6, 8), (7, 7), (7, 9)] {
                assert_eq!(
                    rules::can_announce_child(7, parent, child, open, disabled, ready, free),
                    mask == 13 && parent == 7 && child == 8
                );
            }
        }
        assert!(!rules::can_announce_child(
            u64::MAX,
            u64::MAX,
            0,
            true,
            false,
            true,
            true
        ));
    }
}
