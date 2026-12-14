// Copyright (c) Aptos Foundation
// Licensed pursuant to the Innovation-Enabling Source Code License, available at https://github.com/aptos-labs/aptos-core/blob/main/LICENSE

use crate::{
    dag::{
        order_rule::TOrderRule,
        types::{CertifiedNode, Extensions, Node, NodeCertificate, NodeMetadata},
    },
    payload_manager::{PayloadAvailabilityError, TPayloadManager},
};
use aptos_bitvec::BitVec;
use aptos_config::config::BlockTransactionFilterConfig;
use aptos_consensus_types::{
    block::Block,
    common::{Author, Payload, Round},
};
use aptos_executor_types::ExecutorResult;
use aptos_types::{aggregate_signature::AggregateSignature, transaction::SignedTransaction};
use async_trait::async_trait;

pub(super) const TEST_DAG_WINDOW: u64 = 5;

pub(super) struct MockPayloadManager {}

#[async_trait]
impl TPayloadManager for MockPayloadManager {
    fn prefetch_payload_data(&self, _payload: &Payload, _author: Author, _timestamp: u64) {}

    fn notify_commit(&self, _block_timestamp: u64, _payloads: Vec<Payload>) {}

    fn check_denied_inline_transactions(
        &self,
        _block: &Block,
        _block_txn_filter_config: &BlockTransactionFilterConfig,
    ) -> anyhow::Result<()> {
        Ok(())
    }

    fn check_payload_availability(&self, _block: &Block) -> Result<(), PayloadAvailabilityError> {
        unimplemented!()
    }

    async fn get_transactions(
        &self,
        _block: &Block,
        _block_signers: Option<BitVec>,
    ) -> ExecutorResult<(Vec<SignedTransaction>, Option<u64>, Option<u64>)> {
        Ok((Vec::new(), None, None))
    }
}

pub(super) struct MockOrderRule {}

impl TOrderRule for MockOrderRule {
    fn process_new_node(&self, _node_metadata: &NodeMetadata) {}

    fn process_all(&self) {}
}

pub(crate) fn new_certified_node(
    round: Round,
    author: Author,
    parents: Vec<NodeCertificate>,
) -> CertifiedNode {
    let node = Node::new(
        1,
        round,
        author,
        0,
        vec![],
        Payload::empty(false),
        parents,
        Extensions::empty(),
    );
    CertifiedNode::new(node, AggregateSignature::empty())
}

pub(crate) fn new_node(
    round: Round,
    timestamp: u64,
    author: Author,
    parents: Vec<NodeCertificate>,
) -> Node {
    Node::new(
        1,
        round,
        author,
        timestamp,
        vec![],
        Payload::empty(false),
        parents,
        Extensions::empty(),
    )
}

/// Generate certified nodes for dag given the virtual dag
pub(crate) fn generate_dag_nodes(
    dag: &[Vec<Option<Vec<bool>>>],
    validators: &[Author],
) -> Vec<Vec<Option<CertifiedNode>>> {
    let mut nodes = vec![];
    let mut previous_round: Vec<Option<CertifiedNode>> = vec![];
    for (round, round_nodes) in dag.iter().enumerate() {
        let mut nodes_at_round = vec![];
        for (idx, author) in validators.iter().enumerate() {
            if let Some(bitmask) = &round_nodes[idx] {
                // the bitmask is compressed (without the holes), we need to flatten the previous round nodes
                // to match the index
                let parents: Vec<_> = previous_round
                    .iter()
                    .flatten()
                    .enumerate()
                    .filter(|(idx, _)| *bitmask.get(*idx).unwrap_or(&false))
                    .map(|(_, node)| {
                        NodeCertificate::new(node.metadata().clone(), AggregateSignature::empty())
                    })
                    .collect();
                if round > 1 {
                    assert_eq!(parents.len(), validators.len() * 2 / 3 + 1);
                }
                nodes_at_round.push(Some(new_certified_node(
                    (round + 1) as u64,
                    *author,
                    parents,
                )));
            } else {
                nodes_at_round.push(None);
            }
        }
        previous_round.clone_from(&nodes_at_round);
        nodes.push(nodes_at_round);
    }
    nodes
}
